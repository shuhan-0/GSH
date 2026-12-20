"""Windows Qwen3.5 inference, one live hybrid cache, no network or desktop access."""
import base64
import io
import json
import os
from pathlib import Path
import sys
import time
import uuid

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / 'build' / 'realtime-deps'))
os.environ.update(HF_HUB_OFFLINE='1', HF_HUB_DISABLE_TELEMETRY='1',
                  TOKENIZERS_PARALLELISM='false', OMP_NUM_THREADS='2',
                  OPENBLAS_NUM_THREADS='2', HF_HUB_DISABLE_PROGRESS_BARS='1')
import torch
from PIL import Image
from transformers import AutoImageProcessor, AutoTokenizer, Qwen3_5ForConditionalGeneration
from transformers.models.qwen3_5 import modeling_qwen3_5 as qwen


def emit(**fields):
    print('GSH:' + json.dumps(fields, ensure_ascii=False), flush=True)


def literal(value):
    return str(value).replace('<|', '＜|').replace('|>', '|＞')


class PatchProjection(torch.nn.Module):
    """One complete, non-overlapping Qwen patch per row. Avoid MIOpen's 3D kernel search."""
    def __init__(self, patch):
        super().__init__()
        self.proj = patch.proj
        size = (patch.temporal_patch_size, patch.patch_size, patch.patch_size)
        if not (self.proj.kernel_size == self.proj.stride == size and self.proj.groups == 1
                and self.proj.padding == (0, 0, 0) and self.proj.dilation == (1, 1, 1)):
            raise ValueError('unexpected patch geometry')

    def forward(self, hidden_states):
        weight = self.proj.weight.flatten(1)
        pixels = hidden_states.reshape(-1, weight.shape[1]).to(weight.dtype)
        return torch.nn.functional.linear(pixels, weight, self.proj.bias)


def depthwise(x, weight, bias, activation):
    # Four taps per channel. Accumulate in float before rounding to BF16
    # and applying SiLU, as in the unfused reference implementation.
    n = x.shape[-1] - weight.shape[-1] + 1
    values, taps = x.float(), weight.float()
    out = values[..., :n] * taps[:, 0:1]
    for j in range(1, taps.shape[-1]):
        out.addcmul_(values[..., j:j+n], taps[:, j:j+1])
    if bias is not None:
        out.add_(bias[:, None])
    out = out.to(weight.dtype)
    if activation is not None:
        out = qwen.ACT2FN[activation](out)
    return out.to(x.dtype)


def causal_prefill(hidden_states, weight, bias=None, activation=None, **kwargs):
    padded = torch.nn.functional.pad(hidden_states, (weight.shape[-1] - 1, 0))
    return depthwise(padded, weight, bias, activation)


def causal_decode(hidden_states, conv_state, weight, bias=None, activation=None):
    joined = torch.cat([conv_state, hidden_states], dim=-1)
    conv_state.copy_(joined[..., -conv_state.shape[-1]:])
    width = hidden_states.shape[-1] + weight.shape[-1] - 1
    return depthwise(joined[..., -width:], weight, bias, activation)


class Stream:
    def __init__(self, model, fraction):
        if not 0.25 <= fraction <= 0.5:
            raise ValueError('invalid gpuFraction')
        torch.set_num_threads(2)
        torch.set_num_interop_threads(1)
        torch.cuda.set_per_process_memory_fraction(fraction)
        actual = torch.cuda.memory.get_per_process_memory_fraction()
        if abs(actual - fraction) > 1e-5:
            raise RuntimeError('allocator cap unavailable')
        self.tokenizer = AutoTokenizer.from_pretrained(model, local_files_only=True)
        self.vision = AutoImageProcessor.from_pretrained(model, backend='pil', local_files_only=True)
        self.model = Qwen3_5ForConditionalGeneration.from_pretrained(
            model, local_files_only=True, dtype=torch.bfloat16).to('cuda').eval()
        visual = self.model.model.visual
        visual.patch_embed = PatchProjection(visual.patch_embed).eval()
        # This process owns exactly one model. Bypass MIOpen's per-length
        # search on Windows HIP without changing the installed library.
        if sys.platform == 'win32' and torch.version.hip:
            qwen.causal_conv1d_fn = causal_prefill
            qwen.causal_conv1d_update = causal_decode
        self.limit = 3072
        self.reset()

    def reset(self):
        self.session = uuid.uuid4().hex[:12]
        self.cache = None
        self.tail = None
        self.consumed = self.rope = 0

    def encode(self, text):
        return self.tokenizer.encode(text, add_special_tokens=False)

    def chunk(self, msg, image):
        # The final sampled token has no cache entry until its next forward.
        if self.cache is None:
            ids = self.encode('<|im_start|>system\n' + literal(msg['system']))
        else:
            ids = [self.tail] if self.tail is not None else []
        ids.extend(self.encode('<|im_end|>\n<|im_start|>user\n'))
        if image:
            count = int(image['image_grid_thw'].prod()) // self.vision.merge_size**2
            ids.extend(self.encode('<|vision_start|>'))
            ids.extend([self.model.config.image_token_id] * count)
            ids.extend(self.encode('<|vision_end|>\n'))
        ids.extend(self.encode(literal(msg['task']) +
                               '<|im_end|>\n<|im_start|>assistant\n<think>\n\n</think>\n\n'))
        return ids

    def forward(self, ids, image=None):
        inputs = torch.tensor([ids], dtype=torch.long)
        count = len(ids)
        # Cache length is measured in tokens. Visual RoPE advances by the
        # spatial grid, so the two counters diverge after the first frame.
        positions = torch.arange(self.consumed, self.consumed + count).view(1, 1, -1)
        extra = {}
        if image:
            grid = image['image_grid_thw']
            visual, delta = self.model.model.get_rope_index(
                inputs, (inputs == self.model.config.image_token_id).int(), image_grid_thw=grid)
            visual += self.rope
            self.rope += count + int(delta.item())
            extra = {'pixel_values': image['pixel_values'].to('cuda', dtype=torch.bfloat16),
                     'image_grid_thw': grid.to('cuda')}
        else:
            visual = torch.arange(self.rope, self.rope + count).view(1, 1, -1).expand(3, 1, -1)
            self.rope += count
        pos = torch.cat((positions, visual)).to('cuda')
        out = self.model.model(input_ids=inputs.to('cuda'), position_ids=pos,
                               past_key_values=self.cache, use_cache=True, **extra)
        self.cache = out.past_key_values
        self.consumed += count
        if int(self.cache.get_seq_length()) != self.consumed:
            raise RuntimeError('cache offset mismatch')
        return out.last_hidden_state[:, -1, :]

    def step(self, msg):
        started = time.perf_counter()
        image = None
        if msg.get('png'):
            with Image.open(io.BytesIO(base64.b64decode(msg['png'], validate=True))) as im:
                if im.format != 'PNG' or im.width * im.height > 2_000_000:
                    raise ValueError('invalid image')
                im.thumbnail((512, 384), Image.Resampling.LANCZOS)
                image = self.vision(images=im.convert('RGB'), return_tensors='pt')
        choices = msg.get('choices', '')
        budget = 1 if choices else (40 if msg.get('field') else 80)
        ids = self.chunk(msg, image)
        if self.consumed + len(ids) + budget > self.limit:
            self.reset()
            ids = self.chunk(msg, image)
            if len(ids) + budget > self.limit:
                raise ValueError('context_too_long')
            emit(rotate=True)
        reused = self.consumed
        hidden = self.forward(ids, image)
        head = self.model.get_output_embeddings()
        if choices:
            # Score only the allowed single-token actions, not the whole vocabulary.
            codes = [self.encode(code) for code in choices]
            if any(len(v) != 1 for v in codes):
                raise ValueError('each code must be one token')
            indices = torch.tensor([v[0] for v in codes], device='cuda')
            rows = torch.index_select(head.weight, 0, indices)
            best = int(torch.nn.functional.linear(hidden, rows).float().argmax())
            self.tail = codes[best][0]
            answer, generated, complete = choices[best], 1, True
        else:
            tokens = []
            complete = False
            for _ in range(budget):
                self.tail = int(head(hidden).argmax())
                if self.tail in (self.tokenizer.eos_token_id, self.model.config.text_config.eos_token_id):
                    complete = True
                    break
                tokens.append(self.tail)
                if len(tokens) < budget:
                    hidden = self.forward([self.tail])
            answer, generated = self.tokenizer.decode(tokens, skip_special_tokens=True), len(tokens)
            if complete:
                # The next chunk already starts with the assistant end marker.
                self.tail = None
        emit(request=self.session, answer=answer, complete=complete, inputTokens=len(ids),
             outputTokens=generated, reused=reused, context=self.consumed,
             image=image is not None, peakMiB=torch.cuda.max_memory_reserved() // 2**20,
             ms=round((time.perf_counter() - started) * 1000))


@torch.inference_mode()
def main():
    model = Path(os.environ.get('GSH_MODEL', ROOT / 'build/models/Qwen3.5-0.8B'))
    fraction = float(sys.argv[1])
    engine = Stream(model, fraction)
    emit(ready=True, model=model.name, backend='Windows PyTorch', budget=fraction,
         device=torch.cuda.get_device_name(), limit=engine.limit,
         reservedMiB=torch.cuda.memory_reserved() // 2**20)
    for line in sys.stdin:
        msg = json.loads(line)
        if msg.get('reset'):
            engine.reset()
            if msg.get('idle'):
                torch.cuda.empty_cache()
                torch.cuda.reset_peak_memory_stats()
            emit(reset=True)
        else:
            engine.step(msg)


if __name__ == '__main__':
    main()
