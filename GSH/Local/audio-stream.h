#pragma once
#include "mtmd.h"
#include <algorithm>
#include <array>
#include <cstdint>
#include <string>
#include <string_view>
#include <vector>

// The microphone can be cancelled or superseded. Only a matching, submitted
// WAV may commit these rows to the conversation. Until then no KV is touched.
struct AudioRows {
    std::vector<float> data;
    size_t width = 0;
    size_t prefix_samples = 0;

    size_t count() const { return width ? data.size() / width : 0; }

    bool decode(llama_context *ctx, llama_batch_ext *batch, llama_seq_id seq,
                llama_pos &pos, bool logits_last) const {
        const size_t limit = llama_n_batch(ctx);
        if (!limit) return false;
        for (size_t i = 0; i < count();) {
            llama_batch_ext_clear(batch);
            const auto n = std::min(limit, count() - i);
            for (size_t j = 0; j < n; ++j) {
                const llama_embd row{data.data() + (i + j) * width, 1, width};
                const auto index = llama_batch_ext_add_embd(batch, seq, row);
                const auto p = pos + static_cast<llama_pos>(j);
                const llama_pos positions[] = {p, p, p, 0};
                if (index < 0 || !llama_batch_ext_set_pos(batch, index, positions)
                    || !llama_batch_ext_set_output_logits(batch, index, logits_last && i + j + 1 == count())) {
                    return false;
                }
            }
            if (llama_process(ctx, LLAMA_PROCESS_TYPE_DECODE, batch) != 0) return false;
            pos += static_cast<llama_pos>(n);
            i += n;
        }
        llama_synchronize(ctx);
        return true;
    }
};

class PendingAudio {
public:
    static constexpr size_t max_bytes = 30 * 16000 * 2;

    void reset() { *this = PendingAudio{}; }

    bool push(mtmd_context *vision, int width, bool first, std::string_view pcm) {
        if (first) {
            reset();
            if (width <= 0) return false;
            rows.width = static_cast<size_t>(width);
            stream.reset(mtmd_audio_stream_init(vision, mtmd_audio_stream_params_default()));
        }
        if (!stream || pcm.empty() || pcm.size() % 2 || pcm.size() > max_bytes - prefix.size()
            || !feed(pcm)) {
            reset();
            return false;
        }
        prefix.append(pcm);
        return true;
    }

    AudioRows finish(std::string_view wav) {
        // Consume pending state exactly once, including on mismatch or failure.
        PendingAudio audio = std::move(*this);
        reset();
        if (!audio.stream || !standard_wav(wav)) return {};
        const auto pcm = wav.substr(44);
        if (pcm.substr(0, audio.prefix.size()) != audio.prefix) return {};
        audio.rows.prefix_samples = audio.prefix.size() / 2;
        if (!audio.feed(pcm.substr(audio.prefix.size()))
            || mtmd_audio_stream_flush(audio.stream.get(), true) != 0
            || !audio.drain(true) || !audio.rows.count()) return {};
        return std::move(audio.rows);
    }

private:
    mtmd::audio_stream_ptr stream;
    std::string prefix;
    AudioRows rows;

    static bool standard_wav(std::string_view wav) {
        if (wav.size() <= 44 || wav.size() > 44 + max_bytes || wav.size() % 2) return false;
        auto le32 = [&](size_t offset) {
            const auto *p = reinterpret_cast<const uint8_t *>(wav.data() + offset);
            return uint32_t(p[0]) | uint32_t(p[1]) << 8 | uint32_t(p[2]) << 16 | uint32_t(p[3]) << 24;
        };
        return wav.substr(0, 4) == "RIFF" && le32(4) == wav.size() - 8
            && wav.substr(8, 8) == "WAVEfmt " && le32(16) == 16
            && le32(20) == (1u | 1u << 16) // PCM, mono
            && le32(24) == 16000 && le32(28) == 32000
            && le32(32) == (2u | 16u << 16) // block alignment, sample bits
            && wav.substr(36, 4) == "data" && le32(40) == wav.size() - 44;
    }

    bool feed(std::string_view pcm) {
        std::array<float, 5120> chunk; // 320 ms at 16 kHz
        while (!pcm.empty()) {
            const auto n = std::min(chunk.size(), pcm.size() / 2);
            const auto *p = reinterpret_cast<const uint8_t *>(pcm.data());
            for (size_t i = 0; i < n; ++i) {
                const int v = p[2*i] | int(p[2*i + 1]) << 8;
                chunk[i] = (v >= 32768 ? v - 65536 : v) / 32768.f;
            }
            if (mtmd_audio_stream_push(stream.get(), chunk.data(), n) != 0 || !drain(false)) return false;
            pcm.remove_prefix(n * 2);
        }
        return true;
    }

    bool drain(bool flushing) {
        constexpr size_t max_floats = 64 * 1024 * 1024 / sizeof(float);
        for (;;) {
            const auto n = mtmd_audio_stream_step(stream.get(), LLAMA_TOKEN_NULL);
            if (n <= 0) return n == (flushing ? -1 : 0);
            if (static_cast<size_t>(n) > (max_floats - rows.data.size()) / rows.width
                || (rows.count() && mtmd_audio_stream_is_seq_start(stream.get()))) return false;
            const float *src = mtmd_audio_stream_get_output_embd(stream.get());
            if (!src) return false;
            rows.data.insert(rows.data.end(), src, src + n * rows.width);
        }
    }
};
