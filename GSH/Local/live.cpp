// Multi-slot KV-native llama.cpp + mtmd decoder (live-v3) for GSH Local.
// Designed for KV-shiftable multimodal models (e.g. Gemma 4):
//   - Unified multi-sequence KV pool (n_seq_max=4 or 7, swa_full=true, kv_unified=true)
//   - Zero-copy prefix fork (seq_cp), instant slot teardown (seq_rm)
//   - Mid-sequence visual tape pruning (seq_rm + seq_add)
//   - Speculative tail checkpoint/rollback + 4-slot true-LRU ViT embedding cache
//
// Protocol: READY <n_ctx> live-v3 vision=<0|1> audio=<0|1> sr=<hz> slots=<n> can_shift=<0|1>
// Packet header: <op> <seq> <arg> <n_frames> <after_len>\n
// Ops: 1=Begin, 2=Append, 3=Prime, 4=Interrupt, 5=Speculate, 6=Rollback,
//      7=Fork(dst=seq,src=arg), 8=Drop(seq), 9=PruneImages(seq,keep=arg), 10=Twin(executor=seq,listener=arg), 11=Observe(listener=seq)
#include "llama.h"
#include "mtmd-helper.h"
#include "audio-stream.h"
#include <algorithm>
#include <atomic>
#include <array>
#include <chrono>
#include <cmath>
#include <cstdint>
#include <cstdlib>
#include <cstring>
#include <deque>
#include <fcntl.h>
#include <io.h>
#include <iostream>
#include <limits>
#include <memory>
#include <mutex>
#include <stdexcept>
#include <string>
#include <string_view>
#include <thread>
#include <vector>
#define NOMINMAX
#include <windows.h>

using clock_type = std::chrono::steady_clock;
using std::string;

static constexpr int MAX_SLOTS = 7;

// The same special tokens can appear in public Markdown examples. Track
// delimiter runs across token boundaries, never across real tool responses.
struct CodeSpan {
    char fence = 0, pending = 0;
    size_t width = 0, run = 0;
    void finish_run() {
        if (!run) return;
        if (!fence && (pending == '`' || run >= 3)) {
            fence = pending;
            width = run;
        } else if (pending == fence && (width >= 3 ? run >= width : run == width)) {
            fence = 0;
        }
        run = 0;
    }
    void track(std::string_view s) {
        for (char c : s) {
            if (c != pending) finish_run();
            if (c == '`' || c == '~') { pending = c; ++run; }
        }
    }
};

static void check(bool ok, const char *message) {
    if (!ok) throw std::runtime_error(message);
}

template <auto free_fn, class T>
auto owned(T *ptr) {
    check(ptr != nullptr, "initialization failed");
    return std::unique_ptr<T, decltype(free_fn)>(ptr, free_fn);
}

static string read_bytes(size_t n) {
    string value(n, '\0');
    if (n) check(bool(std::cin.read(value.data(), n)), "truncated packet");
    return value;
}

static long long elapsed_us(clock_type::time_point start) {
    return std::chrono::duration_cast<std::chrono::microseconds>(clock_type::now() - start).count();
}

static void write_hex(const string &s) {
    static const char digits[] = "0123456789abcdef";
    for (unsigned char ch : s) std::cout << digits[ch >> 4] << digits[ch & 15];
}

static bool stdin_interrupted() {
    if (std::cin.rdbuf()->in_avail() > 0) return true;
    DWORD available = 0;
    if (!PeekNamedPipe(GetStdHandle(STD_INPUT_HANDLE), nullptr, 0, nullptr, &available, nullptr)) {
        return GetLastError() == ERROR_BROKEN_PIPE;
    }
    return available > 0;
}

static uint64_t fnv1a64(const void *data, size_t len) {
    const auto *p = static_cast<const unsigned char *>(data);
    uint64_t h = 14695981039346656037ULL;
    for (size_t i = 0; i < len; ++i) {
        h ^= p[i];
        h *= 1099511628211ULL;
    }
    return h;
}

enum Op {
    Begin = 1,
    Append = 2,
    Prime = 3,
    Interrupt = 4,
    Speculate = 5,
    Rollback = 6,
    Fork = 7,
    Drop = 8,
    PruneImages = 9, Twin = 10, Observe = 11, AudioPush = 12, AttachVision = 13,
};

// Video is already decoded RGB24. Each sample follows its presentation-time
// text in the same ordered mtmd input, with no PNG round-trip.
enum MediaKind { MediaImage = 0, MediaAudioBuf = 1, MediaVideo = 2, MediaVideoDetail = 3, MediaVideoPair = 4 };

struct Frame {
    int kind = MediaImage;
    string text;
    string media;
};

struct Packet {
    int op = 0;
    int seq = 0;
    int arg = 0;
    std::vector<Frame> frames;
    string after;

    bool receive() {
        size_t count = 0, after_len = 0;
        if (!(std::cin >> op >> seq >> arg >> count >> after_len)) return false;
        check(op >= Begin && op <= AttachVision, "invalid operation");
        check(seq >= 0 && seq < MAX_SLOTS, "invalid sequence slot");
        check(count <= 19, "too many frames"); // 16 existing entries plus one video window
        check(std::cin.get() == '\n', "invalid header");
        frames.clear();
        for (size_t i = 0; i < count; ++i) {
            int kind = 0;
            size_t tlen = 0, mlen = 0;
            check(bool(std::cin >> kind >> tlen >> mlen) && std::cin.get() == '\n', "invalid frame header");
            check(kind >= MediaImage && kind <= MediaVideoPair, "invalid media kind");
            frames.push_back({kind, read_bytes(tlen), read_bytes(mlen)});
        }
        after = read_bytes(after_len);
        return true;
    }
};

struct ImageSpan {
    llama_pos p0 = 0;
    llama_pos p1 = 0;
    size_t n_tokens = 0;
};

// A validated draft can be followed immediately by the same tool receipt
// and a fresher video. Check the actual mtmd boundaries, including wrapper
// tokens, before retaining any private KV beyond the shared worker fork.
struct ReceiptPrefix {
    std::vector<Frame> frames;
    std::vector<llama_token> text;
    std::vector<size_t> boundaries;
    size_t tokens = 0;

    bool read(const mtmd_input_chunks *chunks, size_t images) {
        for (size_t i = 0; i < mtmd_input_chunks_size(chunks); ++i) {
            const auto *chunk = mtmd_input_chunks_get(chunks, i);
            auto type = mtmd_input_chunk_get_type(chunk);
            size_t count = mtmd_input_chunk_get_n_tokens(chunk);
            tokens += count;
            boundaries.push_back(2 * count + (type == MTMD_INPUT_CHUNK_TYPE_IMAGE));
            if (type == MTMD_INPUT_CHUNK_TYPE_IMAGE) {
                if (--images == 0) return i + 1 < mtmd_input_chunks_size(chunks);
            } else if (type == MTMD_INPUT_CHUNK_TYPE_TEXT) {
                size_t n = 0;
                const auto *p = mtmd_input_chunk_get_tokens_text(chunk, &n);
                if (n != count || (n && !p)) return false;
                if (n) text.insert(text.end(), p, p + n);
            } else return false;
        }
        return false;
    }

    bool matches(const Packet &next, const mtmd_input_chunks *chunks) const {
        if (frames.empty() || next.frames.size() <= frames.size()
            || next.frames[frames.size()].kind != MediaVideo) return false;
        for (size_t i = 0; i < frames.size(); ++i) {
            const auto &f = next.frames[i];
            if (f.kind != MediaImage || f.text != frames[i].text || f.media != frames[i].media) return false;
        }
        ReceiptPrefix other;
        return other.read(chunks, frames.size()) && boundaries == other.boundaries && text == other.text;
    }
};

struct SeqState {
    llama_pos pos = 0;
    size_t used = 0;
    bool active = false;
    bool has_ckpt = false;
    llama_pos ckpt_pos = 0;
    size_t ckpt_used = 0;
    size_t ckpt_images = 0;
    std::vector<ImageSpan> images;
    string listener_close;
    bool prior_call = false;

    void reset() {
        pos = 0;
        used = 0;
        active = false;
        clear_ckpt();
        images.clear();
        listener_close.clear();
        prior_call = false;
    }

    void clear_ckpt() {
        has_ckpt = false;
        ckpt_pos = 0;
        ckpt_used = 0;
        ckpt_images = 0;
    }
};

// Token pieces may split a UTF-8 scalar. Keep its leading bytes until the
// continuation arrives rather than clipping either end of a public draft.
static string complete_text(string &pending) {
    size_t n = pending.size();
    if (n) {
        size_t start = n - 1;
        while (start && (static_cast<unsigned char>(pending[start]) & 0xc0) == 0x80) --start;
        unsigned char c = pending[start];
        size_t width = c < 0xc0 ? 1 : c < 0xe0 ? 2 : c < 0xf0 ? 3 : 4;
        if (start + width > n) n = start;
    }
    string text = pending.substr(0, n);
    pending.erase(0, n);
    return text;
}

struct CachedEmbd {
    string key;
    size_t n_tokens = 0;
    std::vector<float> embd;
    bool streamed = false;
};

static string pair_key(uint64_t a, uint64_t b) {
    return "pair-" + std::to_string(a) + "-" + std::to_string(b);
}

// Speculate common tool syntax. Every token must win greedy decoding.
struct ToolSyntax {
    using Tokens = std::vector<llama_token>;
    std::vector<Tokens> patterns;
    explicit ToolSyntax(const llama_vocab *vocab) {
        if (const char *v = std::getenv("GSH_TOOL_DRAFT"); v && string(v) == "0") return;
        for (const char *s : {
            "<|tool_call>call:screen{actions:[{op:<|\"|>click<|\"|>,x:",
            "<|tool_call>call:control{actions:[{name:<|\"|>",
            "<|tool_call>call:vision{action:<|\"|>",
            "<|tool_call>call:screen{op:<|\"|>click<|\"|>,x:",
            "<|tool_call>call:control{name:<|\"|>",
            "<|\"|>,op:<|\"|>press<|\"|>}]}<tool_call|>",
            "press<|\"|>,role:<|\"|>AXButton<|\"|>}]}<tool_call|>",
            "<|\"|>type<|\"|>,text:<|\"|>",
            "<|\"|>key<|\"|>,key:<|\"|>",
            "<|\"|>drag<|\"|>,toX:",
            "<|\"|>set<|\"|>,text:<|\"|>",
            "<|\"|>}]}<tool_call|>", "}]}<tool_call|>", "}<tool_call|>", ",y:", ",toY:"
        }) {
            Tokens t(64);
            int n = llama_tokenize(vocab,s,std::strlen(s),t.data(),t.size(),false,true);
            if (n > 1) { t.resize(n); patterns.push_back(std::move(t)); }
        }
    }
    Tokens predict(const Tokens &history, llama_token id) const {
        size_t best = 0;
        Tokens guess;
        for (auto &p : patterns) {
            for (size_t j = 0; j+1 < p.size(); ++j) {
                if (id != p[j]) continue;
                size_t n = 0;
                while (n < j && n < history.size() && history[history.size()-1-n] == p[j-1-n]) ++n;
                if ((j && !n) || n+1 <= best) continue;
                best = n+1;
                guess.assign(p.begin()+j,p.end());
            }
        }
        return guess;
    }
};

class LiveDecoder {
    int screenshot_floor;

    // Gemma 4 E-series reduces 3x3 groups of 16px patches to one soft
    // token. Preserve the existing detail floor only on tool images. Sharing
    // a high mtmd floor with every video sample makes a short clip very costly.
    mtmd_bitmap *screen_bitmap(mtmd_bitmap *src) const {
        const uint32_t w = mtmd_bitmap_get_nx(src), h = mtmd_bitmap_get_ny(src);
        const double area = double(w) * h;
        if (!area || !screenshot_floor || !mtmd_bitmap_get_data(src)
            || mtmd_bitmap_get_n_bytes(src) != 3ULL*w*h) return nullptr;
        const double scale = std::sqrt(48.0 * 48 * screenshot_floor / area);
        if (scale <= 1 || std::max(w,h) * scale > 8192) return nullptr;
        const auto nw = uint32_t(std::round(w*scale)), nh = uint32_t(std::round(h*scale));
        const auto *rgb = mtmd_bitmap_get_data(src);
        std::vector<unsigned char> out(3 * nw * nh);
        for (uint32_t y = 0; y < nh; ++y) {
            const float v = std::max(0.f,(y+.5f)*h/nh-.5f);
            const uint32_t j = uint32_t(v), k = std::min(j+1,h-1);
            for (uint32_t x = 0; x < nw; ++x) {
                const float u = std::max(0.f,(x+.5f)*w/nw-.5f);
                const uint32_t a = uint32_t(u), b = std::min(a+1,w-1);
                for (int c = 0; c < 3; ++c) {
                    auto sample = [&](uint32_t row) {
                        return (1-(u-a))*rgb[3*(row*w+a)+c] + (u-a)*rgb[3*(row*w+b)+c];
                    };
                    out[3*(y*nw+x)+c] = static_cast<unsigned char>((1-(v-j))*sample(j)+(v-j)*sample(k)+.5f);
                }
            }
        }
        return mtmd_bitmap_init(nw,nh,out.data());
    }
    llama_context *ctx;
    const llama_vocab *vocab;
    mtmd_context *vision;
    bool has_audio;
    int audio_sr;
    bool can_shift;
    int32_t n_embd_inp = 0;
    bool warmed_media = false;
    std::array<SeqState, MAX_SLOTS> slots{};
    std::deque<CachedEmbd> embd_cache;
    // Only the main thread owns llama_context. Serialize use of the one
    // projector, then release it for the entire autoregressive decode.
    std::mutex projector;
    std::thread encoder;
    std::atomic<bool> generating{false};
    size_t stream_hits = 0;
    uint64_t last_projected_frame = 0;

    // Independent pipe: video arriving mid-token must never look like
    // Interrupt on the control pipe. Ack bounds the stream to one in flight.
    void encode_stream(HANDLE input, HANDLE ack) {
        auto read = [&](void *out, DWORD size) {
            auto *p = static_cast<unsigned char *>(out);
            DWORD n = 0;
            while (size) {
                if (!ReadFile(input, p, size, &n, nullptr) || !n) return false;
                p += n;
                size -= n;
            }
            return true;
        };
        try {
            uint32_t count;
            while (read(&count, sizeof(count)) && (count == 1 || count == 2)) {
                std::vector<std::unique_ptr<mtmd_bitmap, decltype(&mtmd_bitmap_free)>> bitmaps;
                uint64_t hashes[2]{};
                mtmd_input_part parts[2]{};
                const mtmd_input_part *refs[] = {parts, parts+1};
                for (uint32_t i = 0; i < count; ++i) {
                    uint32_t size[2];
                    check(read(size,sizeof(size)) && size[0] && size[0]<=1024 && size[1] && size[1]<=1024,
                          "invalid stream size");
                    string media(8 + size[0]*size[1]*3, '\0');
                    std::memcpy(media.data(),size,8);
                    check(read(media.data()+8, DWORD(media.size()-8)), "stream ended");
                    hashes[i] = fnv1a64(media.data(),media.size());
                    auto bm = owned<mtmd_bitmap_free>(mtmd_bitmap_init(size[0],size[1],
                        reinterpret_cast<const unsigned char *>(media.data()+8)));
                    mtmd_bitmap_set_mergeable(bm.get(),count==2);
                    mtmd_bitmap_set_is_video(bm.get(),count==2);
                    parts[i] = {nullptr,bm.get()};
                    bitmaps.push_back(std::move(bm));
                }
                const string key = count==2 ? pair_key(hashes[0],hashes[1]) : "rgb24-" + std::to_string(hashes[0]);
                unsigned char result = 1;
                {
                    // Never queue stale projection work behind an action prefill.
                    // Within one decision encode (A,B), (C,D) instead of
                    // projecting B twice. A new request resets the boundary.
                    std::unique_lock<std::mutex> lock(projector, std::try_to_lock);
                    if (lock && !(count == 2 && last_projected_frame == hashes[0]) &&
                        std::none_of(embd_cache.begin(),embd_cache.end(),[&](const auto &e){return e.key==key;})) {
                        auto chunks = owned<mtmd_input_chunks_free>(mtmd_input_chunks_init());
                        check(!mtmd_tokenize_from_parts(vision,chunks.get(),refs,count,false),"stream tokenize failed");
                        const mtmd_input_chunk *image = nullptr;
                        for (size_t i=0; i<mtmd_input_chunks_size(chunks.get()); ++i) {
                            auto *chunk = mtmd_input_chunks_get(chunks.get(),i);
                            if (mtmd_input_chunk_get_type(chunk)!=MTMD_INPUT_CHUNK_TYPE_IMAGE) continue;
                            check(!image, "stream pair did not merge");
                            image=chunk;
                        }
                        check(image && n_embd_inp>0 && !mtmd_encode_chunk(vision,image),"stream encode failed");
                        auto *data = mtmd_get_output_embd(vision);
                        check(data, "missing projected video");
                        size_t n = mtmd_input_chunk_get_n_tokens(image);
                        if (embd_cache.size()>=4) embd_cache.pop_front();
                        embd_cache.push_back({key,n,{data,data+n*n_embd_inp},true});
                        last_projected_frame = hashes[count-1];
                        result = generating.load() ? 3 : 2;
                    }
                }
                DWORD written;
                if (!WriteFile(ack,&result,1,&written,nullptr)) break;
            }
        } catch (const std::exception &e) {
            std::cerr << "video encoder: " << e.what() << std::endl;
        }
        CloseHandle(input);
        CloseHandle(ack);
    }

    // Unified KV cells count once, even when a prefix belongs to several
    // sequences. Each fork shares its source's prefix with the same ancestors.
    std::array<std::array<size_t, MAX_SLOTS>, MAX_SLOTS> shared{};
    int listener = -1;
    size_t shared_images = 0;

    size_t pool_used() const {
        size_t total = 0;
        const size_t limit = std::numeric_limits<size_t>::max();
        for (int i = 0; i < MAX_SLOTS; ++i) {
            size_t overlap = 0;
            for (int j = 0; j < i; ++j) overlap = std::max(overlap, shared[i][j]);
            // A stale shared-prefix entry must never wrap the unsigned count
            // and make the decoder believe the pool is nearly empty. Count
            // the whole slot when the matrix is inconsistent. This is a safe
            // overestimate until the shared-prefix relation is repaired.
            const size_t unique = slots[i].used >= overlap
                ? slots[i].used - overlap
                : slots[i].used;
            total = total > limit - unique ? limit : total + unique;
        }
        return total;
    }

    bool fits(size_t occupied, size_t extra, size_t reserve = 1) const {
        const size_t capacity = llama_n_ctx(ctx);
        return occupied <= capacity && extra <= capacity - occupied
            && reserve <= capacity - occupied - extra;
    }

    void fork_prefix(int src, int dst) {
        llama_memory_seq_cp(llama_get_memory(ctx), src, dst, 0, -1);
        slots[dst] = slots[src];
        for (int i = 0; i < MAX_SLOTS; ++i) {
            if (i != dst) shared[i][dst] = shared[dst][i] = i == src ? slots[src].used : shared[src][i];
        }
    }

    void clear_slot(int seq) {
        if (listener >= 0 && (seq == listener || seq == 5-listener)) listener = -1;
        for (int i = 0; i < MAX_SLOTS; ++i) shared[seq][i] = shared[i][seq] = 0;
        llama_memory_seq_rm(llama_get_memory(ctx), seq, -1, -1);
        slots[seq].reset();
    }

    void save_ckpt(int seq) {
        auto &s = slots[seq];
        if (s.has_ckpt) return;
        s.ckpt_pos = s.pos;
        s.ckpt_used = s.used;
        s.ckpt_images = s.images.size();
        s.has_ckpt = true;
    }

    void restore_ckpt(int seq) {
        auto &s = slots[seq];
        if (!s.has_ckpt) return;
        check(llama_memory_seq_rm(llama_get_memory(ctx), seq, s.ckpt_pos, -1), "fast rollback failed");
        s.pos = s.ckpt_pos;
        s.used = s.ckpt_used;
        if (s.images.size() > s.ckpt_images) s.images.resize(s.ckpt_images);
    }

    void warmup_shaders(bool chatml) {
        if (warmed_media) return;
        // Never clear KV memory if any slot already holds active state (e.g. lazy Slot 2 prime
        // during Queen escalation after reset() or GSH_PRELOAD=0).
        for (const auto &s : slots) {
            if (s.active) {
                warmed_media = true;
                return;
            }
        }
        warmed_media = true;
        auto mem = llama_get_memory(ctx);
        // Exercise the same image/prefill kernels as a normal live view.
        const int w = chatml ? 480 : 64, h = chatml ? 300 : 64;
        std::vector<unsigned char> rgb(w * h * 3, 180);
        auto img = owned<mtmd_bitmap_free>(mtmd_bitmap_init(w, h, rgb.data()));
        auto chunks = owned<mtmd_input_chunks_free>(mtmd_input_chunks_init());
        mtmd_input_part part{nullptr, img.get()};
        const string prefix = "<|im_start|>user\n", suffix = "\nDescribe this image.<|im_end|>\n<|im_start|>assistant\n";
        mtmd_input_text head{prefix.data(), prefix.size(), false, true};
        mtmd_input_text tail{suffix.data(), suffix.size(), false, true};
        mtmd_input_part before{&head, nullptr}, after{&tail, nullptr};
        const mtmd_input_part *parts[] = {&before, &part, &after};
        if (mtmd_tokenize_from_parts(vision, chunks.get(), chatml ? parts : parts+1, chatml ? 3 : 1, false) == 0) {
            llama_pos p = 0;
            mtmd_helper_eval_chunks(vision, ctx, chunks.get(), 0, 0, 512, chatml, &p);
            llama_synchronize(ctx);
        }
        llama_memory_clear(mem, true);

        if (has_audio && audio_sr > 0) {
            std::vector<float> silence(static_cast<size_t>(audio_sr / 4), 0.0f);
            auto abmp = owned<mtmd_bitmap_free>(mtmd_bitmap_init_from_audio(silence.size(), silence.data()));
            auto achunks = owned<mtmd_input_chunks_free>(mtmd_input_chunks_init());
            mtmd_input_part apart{nullptr, abmp.get()};
            const mtmd_input_part *aparts[] = {&apart};
            if (mtmd_tokenize_from_parts(vision, achunks.get(), aparts, 1, false) == 0) {
                llama_pos p = 0;
                mtmd_helper_eval_chunks(vision, ctx, achunks.get(), 0, 0, 512, false, &p);
                llama_synchronize(ctx);
            }
            llama_memory_clear(mem, true);
        }
        for (auto &s : slots) s.reset();
    }

    bool eval_chunks_cached(
        int seq,
        const mtmd_input_chunks *chunks,
        const std::vector<uint64_t> &media_hashes,
        bool logits_last,
        bool interruptible,
        long long &vit_us,
        long long &llm_us,
        size_t skip = 0
    ) {
        auto &s = slots[seq];
        const size_t n = mtmd_input_chunks_size(chunks);
        size_t media_idx = 0;
        for (size_t i = 0; i < n; ++i) {
            // An in-flight batch may already have returned or changed while
            // we were preparing the next observation. Skip unused GPU work.
            if (interruptible && stdin_interrupted()) return false;
            const auto *chunk = mtmd_input_chunks_get(chunks, i);
            const auto type = mtmd_input_chunk_get_type(chunk);
            if (i < skip) {
                if (type == MTMD_INPUT_CHUNK_TYPE_IMAGE) ++media_idx;
                continue;
            }
            const bool want_logits = logits_last && (i + 1 == n);
            if (type == MTMD_INPUT_CHUNK_TYPE_IMAGE) {
                const uint64_t fallback_hash = media_idx < media_hashes.size() ? media_hashes[media_idx] : 0;
                ++media_idx;
                const char *cid = mtmd_input_chunk_get_id(chunk);
                string key = (cid && cid[0] != '\0')
                    ? string(cid)
                    : (fallback_hash ? std::to_string(fallback_hash) : string());
                const size_t n_tok = mtmd_input_chunk_get_n_tokens(chunk);
                float *embd_ptr = nullptr;
                auto it = std::find_if(embd_cache.begin(), embd_cache.end(), [&](const CachedEmbd &e) {
                    return !key.empty() && e.key == key && e.n_tokens == n_tok;
                });
                if (it != embd_cache.end()) {
                    if (it->streamed) ++stream_hits;
                    if (it + 1 != embd_cache.end()) std::rotate(it, it + 1, embd_cache.end());
                    embd_ptr = embd_cache.back().embd.data();
                } else {
                    auto tv = clock_type::now();
                    check(mtmd_encode_chunk(vision, chunk) == 0, "vision encode failed");
                    float *raw = mtmd_get_output_embd(vision);
                    check(raw != nullptr, "vision embeddings unavailable");
                    vit_us += elapsed_us(tv);
                    if (!key.empty() && n_embd_inp > 0) {
                        const size_t floats = n_tok * static_cast<size_t>(n_embd_inp);
                        CachedEmbd entry;
                        entry.key = std::move(key);
                        entry.n_tokens = n_tok;
                        entry.embd.assign(raw, raw + floats);
                        if (embd_cache.size() >= 4) embd_cache.pop_front();
                        embd_cache.push_back(std::move(entry));
                        embd_ptr = embd_cache.back().embd.data();
                    } else {
                        embd_ptr = raw;
                    }
                }
                if (interruptible && stdin_interrupted()) return false;
                const llama_pos p0 = s.pos;
                auto tl = clock_type::now();
                check(mtmd_helper_decode_image_chunk(vision, ctx, chunk, embd_ptr, s.pos, seq, llama_n_batch(ctx), &s.pos, nullptr, nullptr) == 0,
                      "vision prefill failed");
                llama_synchronize(ctx);
                llm_us += elapsed_us(tl);
                if (s.pos > p0) s.images.push_back({p0, s.pos, n_tok});
            } else {
                if (type == MTMD_INPUT_CHUNK_TYPE_AUDIO) ++media_idx;
                auto tl = clock_type::now();
                check(mtmd_helper_eval_chunk_single(vision, ctx, chunk, s.pos, seq, llama_n_batch(ctx), want_logits, &s.pos) == 0,
                      "prefill failed");
                llama_synchronize(ctx);
                llm_us += elapsed_us(tl);
            }
        }
        return true;
    }

    size_t prune_old_images(int seq, size_t keep_last, size_t &removed_imgs) {
        removed_imgs = 0;
        auto &s = slots[seq];
        if (!can_shift || !s.active || s.has_ckpt || s.images.size() <= keep_last) return 0;
        auto mem = llama_get_memory(ctx);
        const size_t drop_n = s.images.size() - keep_last;
        size_t freed = 0;
        // Excise from newest-to-drop down to oldest so earlier spans' indices stay valid during loop.
        for (size_t idx = drop_n; idx-- > 0;) {
            if (seq == listener && idx < shared_images) break;
            const auto span = s.images[idx];
            const llama_pos delta = span.p1 - span.p0;
            if (delta <= 0) continue;
            if (!llama_memory_seq_rm(mem, seq, span.p0, span.p1)) break;
            llama_memory_seq_add(mem, seq, span.p1, -1, -delta);
            s.pos -= delta;
            s.used = s.used > span.n_tokens ? s.used - span.n_tokens : 0;
            freed += span.n_tokens;
            ++removed_imgs;
            for (size_t j = idx + 1; j < s.images.size(); ++j) {
                s.images[j].p0 -= delta;
                s.images[j].p1 -= delta;
            }
            s.images.erase(s.images.begin() + static_cast<ptrdiff_t>(idx));
        }
        return freed;
    }

public:
    LiveDecoder(llama_context *c, const llama_model *m, const llama_vocab *v, mtmd_context *mm, int floor)
        : screenshot_floor(floor), ctx(c), vocab(v), vision(mm) {
        has_audio = mtmd_support_audio(vision);
        audio_sr = has_audio ? mtmd_get_audio_sample_rate(vision) : 0;
        can_shift = llama_memory_can_shift(llama_get_memory(ctx));
        n_embd_inp = llama_model_n_embd_inp(m);
    }

    bool supports_audio() const { return has_audio; }
    void join_encoder() {
        if (encoder.joinable()) encoder.join();
    }
    ~LiveDecoder() { join_encoder(); }
    int audio_sample_rate() const { return audio_sr; }
    bool supports_shift() const { return can_shift; }

    void run(bool chatml, bool warm_worker) {
        if (warm_worker) warmup_shaders(true);
        auto batch = owned<llama_batch_ext_free>(llama_batch_ext_init(ctx));
        auto sampler = owned<llama_sampler_free>(llama_sampler_chain_init(llama_sampler_chain_default_params()));
        llama_sampler_chain_add(sampler.get(), llama_sampler_init_top_k(20));
        llama_sampler_chain_add(sampler.get(), llama_sampler_init_top_p(0.95f, 1));
        llama_sampler_chain_add(sampler.get(), llama_sampler_init_temp(0.6f));
        llama_sampler_chain_add(sampler.get(), llama_sampler_init_dist(137));

        auto advance = [&](int seq, llama_token id) {
            auto &s = slots[seq];
            llama_batch_ext_clear(batch.get());
            int idx = llama_batch_ext_add_token(batch.get(), seq, id);
            check(idx >= 0 && llama_batch_ext_set_pos(batch.get(), idx, &s.pos)
                      && llama_batch_ext_set_output_logits(batch.get(), idx, true),
                  "invalid decode position");
            check(llama_process(ctx, LLAMA_PROCESS_TYPE_DECODE, batch.get()) == 0, "decode failed");
            ++s.used;
            ++s.pos;
        };

        // Worker Append 2 saves a greedy proposal, 3 verifies it on a restored fork.
        std::vector<llama_token> draft;
        const ToolSyntax syntax(vocab);
        ReceiptPrefix receipt;
        PendingAudio pending_audio;
        Packet pkt;
        while (pkt.receive()) {
            if (pkt.op == AttachVision) {
                check(chatml && !encoder.joinable() && pkt.after.size()==2*sizeof(uintptr_t), "invalid stream handles");
                uintptr_t handles[2];
                std::memcpy(handles,pkt.after.data(),sizeof(handles));
                encoder = std::thread(&LiveDecoder::encode_stream,this,HANDLE(handles[0]),HANDLE(handles[1]));
                continue;
            }
            const bool verify_receipt = pkt.op == Append && pkt.seq == 1 && pkt.arg == 4;
            if (!verify_receipt) receipt = {};
            if (pkt.op == Interrupt) continue;
            if (pkt.op == AudioPush) {
                bool ok = pkt.arg == 2;
                if (ok) pending_audio.reset();
                else if (pkt.seq == 0 && pkt.frames.size() == 1 && pkt.frames[0].kind == MediaAudioBuf
                         && audio_sr == 16000 && mtmd_support_audio_stream(vision)) {
                    ok = pending_audio.push(vision, n_embd_inp, pkt.arg == 0, pkt.frames[0].media);
                }
                std::cout << "AUDIO " << ok << std::endl;
                continue;
            }
            auto start = clock_type::now();
            const int seq = pkt.seq;
            check(static_cast<unsigned>(seq) < llama_n_seq_max(ctx), "inactive sequence slot");
            auto &slot = slots[seq];

            // A completed proposal leaves a listener for the in-flight
            // batch. Retire the sibling before any shared position shift.
            if ((seq == 1 || seq == 4) && listener >= 0 &&
                (pkt.op == PruneImages || pkt.op == Twin || pkt.op == Prime || pkt.op == Fork)) {
                clear_slot(5-seq);
            }
            if (pkt.op == Observe) {
                check(listener == seq, "no pending twin proposal");
                size_t removed = 0;
                prune_old_images(seq, 1, removed);
            }

            if (pkt.op == Drop) {
                clear_slot(seq);
                std::cout << "DROPPED " << seq << " " << elapsed_us(start) << std::endl;
                continue;
            }

            if (pkt.op == Rollback) {
                if (slot.has_ckpt) {
                    restore_ckpt(seq);
                    slot.clear_ckpt();
                }
                std::cout << "ROLLED_BACK " << slot.used << " " << elapsed_us(start) << std::endl;
                continue;
            }

            if (pkt.op == PruneImages) {
                const size_t keep = pkt.arg > 0 ? static_cast<size_t>(pkt.arg) : 0;
                size_t removed_imgs = 0;
                const size_t freed = prune_old_images(seq, keep, removed_imgs);
                std::cout << "PRUNED " << seq << " " << removed_imgs << " " << freed << " "
                          << slot.used << " " << elapsed_us(start) << std::endl;
                continue;
            }

            if (pkt.op == Fork) {
                const int src = pkt.arg;
                check(src >= 0 && src < MAX_SLOTS && src != seq, "invalid fork source");
                check(slots[src].active && !slots[src].has_ckpt, "fork source unavailable");
                clear_slot(seq);
                fork_prefix(src,seq);
                slot.clear_ckpt();
                if (pkt.frames.empty() && pkt.after.empty()) {
                    std::cout << "FORKED " << seq << " " << slot.used << " " << elapsed_us(start) << std::endl;
                    continue;
                }
                // A suffix on a fork is a normal non-generating prefill. Use
                // the same media validation and capacity checks as Append.
            }

            // A listener may be in a private channel when a frame arrives
            // or ownership changes. Balance the channel without losing its KV.
            if ((pkt.op == Twin || pkt.op == Observe || (chatml && pkt.op == Append)) && !slot.listener_close.empty()) {
                auto &first = pkt.frames.empty() ? pkt.after : pkt.frames.front().text;
                first.insert(0,slot.listener_close);
            }
            const bool fresh = (pkt.op == Begin || pkt.op == Prime);
            if (!fresh) {
                check(slot.active, pkt.op == Speculate ? "cannot speculate before begin or prime" : "cannot append before begin or prime");
            }

            std::unique_lock<std::mutex> vision_guard(projector);
            last_projected_frame = 0;
            stream_hits = 0;
            auto chunks = owned<mtmd_input_chunks_free>(mtmd_input_chunks_init());
            auto audio_suffix = owned<mtmd_input_chunks_free>(mtmd_input_chunks_init());
            AudioRows voice;
            if (seq == 0 && (pkt.op == Begin || pkt.op == Append)) {
                if (!pkt.frames.empty() && pkt.frames.back().kind == MediaAudioBuf && !pkt.after.empty())
                    voice = pending_audio.finish(pkt.frames.back().media);
                else pending_audio.reset();
            }
            std::vector<std::unique_ptr<mtmd_bitmap, decltype(&mtmd_bitmap_free)>> bitmaps;
            std::vector<mtmd_input_text> texts;
            std::vector<mtmd_input_part> input;
            std::vector<uint64_t> media_hashes;
            texts.reserve(pkt.frames.size() + 1);
            auto add_text = [&](const string &s) {
                texts.push_back({s.c_str(), s.size(), false, true});
                input.push_back({&texts.back(), nullptr});
            };
            bool second = false;
            for (const auto &frame : pkt.frames) {
                const bool paired = frame.kind == MediaVideoPair;
                check(!second || (paired && frame.text.empty()), "non-adjacent video pair");
                check(!paired || (chatml && !frame.media.empty()), "invalid video pair");
                if (!frame.text.empty()) add_text(frame.text);
                if (voice.count() && &frame == &pkt.frames.back()) break;
                if (frame.media.empty()) continue;
                if (frame.kind == MediaVideo || frame.kind == MediaVideoDetail || paired) {
                    uint32_t w, h;
                    check(frame.media.size() >= 8, "short video sample");
                    std::memcpy(&w, frame.media.data(), 4);
                    std::memcpy(&h, frame.media.data()+4, 4);
                    check(w && h && w <= 1024 && h <= 1024 && frame.media.size() == 8 + w*h*3, "invalid RGB24 dimensions");
                    auto *bm = mtmd_bitmap_init(w, h, reinterpret_cast<const unsigned char *>(frame.media.data()+8));
                    check(bm != nullptr, "video bitmap initialization failed");
                    bitmaps.emplace_back(bm, mtmd_bitmap_free);
                    if (frame.kind == MediaVideoDetail) {
                        if (auto *scaled = screen_bitmap(bm)) {
                            bitmaps.back().reset(scaled);
                            bm = scaled;
                        }
                    }
                    mtmd_bitmap_set_mergeable(bm, paired || !chatml);
                    mtmd_bitmap_set_is_video(bm, paired || !chatml);
                    const auto hash = fnv1a64(frame.media.data(), frame.media.size());
                    if (paired) {
                        if (second) {
                            // mtmd exposes only the first ID for a temporal patch.
                            // The cache must distinguish (A,B), (A,C) and (B,A).
                            auto *first = bitmaps[bitmaps.size()-2].get();
                            check(mtmd_bitmap_get_nx(first)==w && mtmd_bitmap_get_ny(first)==h,
                                  "video pair geometry changed");
                            string key = pair_key(media_hashes.back(),hash);
                            mtmd_bitmap_set_id(first, key.c_str());
                            mtmd_bitmap_set_id(bm, key.c_str());
                            media_hashes.back() = fnv1a64(key.data(), key.size());
                        } else media_hashes.push_back(hash);
                        second = !second;
                    } else {
                        const char *prefix = frame.kind == MediaVideoDetail ? "rgb24-detail-" : "rgb24-";
                        mtmd_bitmap_set_id(bm, (prefix + std::to_string(hash)).c_str());
                        media_hashes.push_back(hash);
                    }
                    input.push_back({nullptr, bm});
                    continue;
                }
                const bool image = frame.kind == MediaImage;
                check(image || has_audio, "model does not support audio input");
                auto media = mtmd_helper_bitmap_init_from_buf(
                    vision, reinterpret_cast<const unsigned char *>(frame.media.data()),
                    frame.media.size(), false, mtmd_helper_init_opt_default());
                bitmaps.emplace_back(media.bitmap, mtmd_bitmap_free);
                check(media.bitmap != nullptr, image ? "invalid PNG" : "invalid audio buffer");
                if (image) {
                    if (auto *scaled = screen_bitmap(media.bitmap)) {
                        bitmaps.back().reset(scaled);
                        media.bitmap = scaled;
                    }
                }
                media_hashes.push_back(image ? fnv1a64(frame.media.data(), frame.media.size()) : 0);
                input.push_back({nullptr, media.bitmap});
            }
            if (voice.count()) {
                mtmd_input_text tail{pkt.after.c_str(), pkt.after.size(), false, true};
                mtmd_input_part text_part{&tail, nullptr};
                const mtmd_input_part *tail_parts[] = { &text_part };
                check(mtmd_tokenize_from_parts(vision, audio_suffix.get(), tail_parts, 1, false) == 0, "audio suffix failed");
            } else if (!pkt.after.empty() || input.empty()) add_text(pkt.after);
            check(!second, "incomplete video pair");
            std::vector<const mtmd_input_part *> parts;
            parts.reserve(input.size());
            for (const auto &part : input) parts.push_back(&part);
            check(parts.empty() || mtmd_tokenize_from_parts(vision, chunks.get(), parts.data(), parts.size(), fresh) == 0,
                  "tokenization failed");

            size_t appended = mtmd_helper_get_n_tokens(chunks.get()) + voice.count() + mtmd_helper_get_n_tokens(audio_suffix.get());
            size_t skip = 0, receipt_tokens = 0;
            if (verify_receipt) {
                const auto &base = slots[4];
                check(base.active && shared[seq][4] == base.used, "missing verification fork");
                if (receipt.matches(pkt, chunks.get()) && slot.images.size() == base.images.size() + receipt.frames.size()
                    && receipt.tokens < appended && base.used + receipt.tokens <= slot.used
                    && llama_memory_seq_rm(llama_get_memory(ctx), seq, slot.images.back().p1, -1)) {
                    // Discard the previous response closing tokens and the
                    // entire generated draft. Always evaluate the new video.
                    slot.pos = slot.images.back().p1;
                    receipt_tokens = receipt.tokens;
                    slot.used = base.used + receipt_tokens;
                    appended -= receipt_tokens;
                    skip = receipt.boundaries.size();
                } else {
                    clear_slot(seq);
                    fork_prefix(4, seq);
                }
                receipt = {};
            }
            const size_t base_used = fresh ? 0 : (pkt.op == Speculate && slot.has_ckpt ? slot.ckpt_used : slot.used);
            // A fresh prefill replaces only cells unique to this sequence.
            const size_t overlap = *std::max_element(shared[seq].begin(),shared[seq].end());
            const size_t pool = pool_used();
            const size_t retained = std::max(base_used,overlap);
            const size_t reclaimed = slot.used > retained ? slot.used - retained : 0;
            const size_t effective = pool >= reclaimed ? pool - reclaimed : pool;
            if (!fits(effective, appended)) {
                if (pkt.op == Speculate && slot.has_ckpt) {
                    restore_ckpt(seq);
                    slot.clear_ckpt();
                } else if (fresh || pkt.op == Fork) {
                    clear_slot(seq);
                }
                std::cout << "FULL " << base_used << " " << appended << std::endl;
                continue;
            }

            if (fresh) {
                if (pkt.op == Prime) warmup_shaders(chatml);
                clear_slot(seq);
            } else if (pkt.op == Speculate) {
                if (slot.has_ckpt) {
                    restore_ckpt(seq);
                } else {
                    save_ckpt(seq);
                }
            } else {
                // Append commits any active speculative prefill in place (zero rollback!).
                slot.clear_ckpt();
            }

            const size_t reused = slot.used;
            long long vit_us = 0, llm_us = 0;
            const bool need_logits = (pkt.op == Begin || pkt.op == Append || pkt.op == Twin || pkt.op == Observe);
            const auto start_pos = slot.pos;
            const auto start_images = slot.images.size();
            // Reuse the projected RGB features for a second worker pass
            // on the same view. mtmd still handles M-RoPE and deep-stack
            // decoding for every prompt. Never reuse generated coordinates.
            const bool worker = pkt.op == Begin && (pkt.arg & 31) == 5;
            const bool ground = pkt.op == Begin && pkt.arg == 2;
            const bool cache_rgb = (worker || ground || encoder.joinable()) && !pkt.frames.empty() &&
                std::all_of(pkt.frames.begin(), pkt.frames.end(), [](const auto &f) {
                    return f.kind == MediaVideo || f.kind == MediaVideoPair;
                });
            if (chatml && !cache_rgb) {
                check(mtmd_helper_eval_chunks(vision, ctx, chunks.get(), slot.pos, seq, 512,
                      need_logits, &slot.pos) == 0, "ChatML prefill failed");
                llama_synchronize(ctx);
                llm_us = elapsed_us(start);
            } else if (!eval_chunks_cached(seq, chunks.get(), media_hashes, need_logits && !voice.count(),
                                    pkt.op == Observe || pkt.op == Speculate, vit_us, llm_us, skip)) {
                // Nobody else owns this private tail. Preserve the earlier
                // assessment (including an open channel) for the next frame.
                if (slot.pos != start_pos) {
                    check(llama_memory_seq_rm(llama_get_memory(ctx),seq,start_pos,-1), "observation rollback failed");
                    slot.pos = start_pos;
                    slot.images.resize(start_images);
                }
                if (pkt.op == Speculate) slot.clear_ckpt();
                const auto elapsed = elapsed_us(start);
                std::cout << "STOP " << reused << " 0 0 " << slot.used << " " << slot.pos << " "
                          << elapsed << " " << elapsed << " 0 none " << vit_us << " " << llm_us << std::endl;
                continue;
            }
            if (voice.count()) {
                auto begin = clock_type::now();
                check(voice.decode(ctx, batch.get(), seq, slot.pos, false), "streaming audio prefill failed");
                llm_us += elapsed_us(begin);
                check(eval_chunks_cached(seq, audio_suffix.get(), {}, true, false, vit_us, llm_us), "audio suffix prefill failed");
                std::cout << "AUDIO_USED " << voice.prefix_samples << std::endl;
            }
            if (pkt.op == Twin || pkt.op == Observe || chatml) slot.listener_close.clear();
            slot.used += appended;
            slot.active = true;
            const auto prefill = elapsed_us(start);
            vision_guard.unlock();

            if (pkt.op == Fork) {
                std::cout << "FORKED " << seq << " " << slot.used << " " << prefill << std::endl;
                continue;
            }
            if (pkt.op == Prime) {
                std::cout << "PRIMED " << slot.used << " " << prefill << std::endl;
                continue;
            }
            if (pkt.op == Speculate) {
                std::cout << "SPECULATED " << slot.used << " " << prefill << " " << vit_us << " " << llm_us << std::endl;
                continue;
            }

            size_t output = 0;
            size_t private_tokens = 0;
            const bool twin = pkt.op == Twin;
            const int peer = pkt.arg;
            const auto prefix = twin ? slot : SeqState{};
            const bool proposal = pkt.op == Append && seq == 1 && pkt.arg == 2;
            const bool verify = pkt.op == Append && seq == 1 && (pkt.arg == 3 || verify_receipt);
            if (proposal && !pkt.frames.empty() && slot.images.size() == start_images + pkt.frames.size()
                && std::all_of(pkt.frames.begin(), pkt.frames.end(), [](const Frame &f) {
                    return f.kind == MediaImage && !f.media.empty();
                }) && receipt.read(chunks.get(), pkt.frames.size())) {
                receipt.frames = std::move(pkt.frames);
            }
            if (proposal) draft.clear();
            bool hidden = !twin && !proposal && !verify && pkt.arg != 0;
            size_t paired = 0, observer_tokens = 0, updates = 0, listener_input = 0;
            bool final_check = false, listener_waiting = false;
            string pending, decision, public_text;
            CodeSpan listener_code;
            std::vector<llama_token> suffix;
            const SeqState *reported = &slot;
            if (twin) {
                check(llama_n_seq_max(ctx) >= 5 && ((seq == 1 && peer == 4) || (seq == 4 && peer == 1)), "invalid twins");
                clear_slot(peer);
                fork_prefix(seq,peer);
                listener = peer;
                shared_images = prefix.images.size();
            }
            // Keep a single independent KV suffix throughout this proposal.
            // No listener text goes to stdout, tool parsing, or the executor.
            // Greedy selection needs just the last row. Avoid rebuilding an
            // entire token_data array for the peer on every executor token.
            const auto greedy = [&](int index = -1) -> llama_token {
                const float *row = llama_get_logits_ith(ctx, index);
                check(row != nullptr, "greedy logits missing");
                return static_cast<llama_token>(std::max_element(row, row + llama_vocab_n_tokens(vocab)) - row);
            };
            if (chatml) {
                generating.store(true);
                // Only a complete assistant turn containing exactly one call
                // can dispatch. Rust validates the family-specific payload.
                // Close a one-token private vote on the next append, including
                // after an interruption or a fallback to full vision.
                const bool route = pkt.arg == 4 || pkt.arg == 6;
                // A review can describe evidence or uncertainty but cannot
                // start a new tool call. Other turns retain their vocabulary.
                llama_token blocked = LLAMA_TOKEN_NULL;
                if (pkt.arg == 7 && llama_tokenize(vocab, "<tool_call>", 11, &blocked, 1, false, true) != 1)
                    blocked = LLAMA_TOKEN_NULL;
                if (pkt.arg == 6) slot.listener_close = "\n</parameter>\n</function>\n</tool_call>";
                if (pkt.arg == 4) slot.listener_close = "\"}}</tool_call>";
                string response, status = "LIMIT";
                bool text = false, thinking = pkt.arg == 1;
                CodeSpan chat_code;
                bool new_line = true;
                while (fits(pool_used(), 1, 0)) {
                    if (stdin_interrupted()) { status = "STOP"; break; }
                    auto id = greedy();
                    if (id == blocked) {
                        const auto *row = llama_get_logits_ith(ctx, -1);
                        const auto *end = row + llama_vocab_n_tokens(vocab);
                        const auto *left = std::max_element(row, row + id);
                        const auto *right = std::max_element(row + id + 1, end);
                        id = static_cast<llama_token>((right == end || (id && *left >= *right) ? left : right) - row);
                    }
                    if (worker && pkt.arg != 5 && !output && !llama_vocab_is_eog(vocab, id)) {
                        // The model chooses the instruction. Restrict only the
                        // verb, including wait, finish and handoff. Rust still
                        // validates the complete line before dispatch.
                        const auto *scores = llama_get_logits_ith(ctx, -1);
                        float best = -std::numeric_limits<float>::infinity();
                        for (const char verb : std::string_view("PCMDKRTSVWF?")) {
                            if (verb != 'V' && verb != 'W' && verb != 'F' && verb != '?' &&
                                !(pkt.arg & (1u << (5 + verb - 'A')))) continue;
                            llama_token token;
                            if (llama_tokenize(vocab, &verb, 1, &token, 1, false, false) == 1
                                && scores[token] > best) {
                                best = scores[token];
                                id = token;
                            }
                        }
                    } else if (route) {
                        // Choose one complete verb. An arbitrary prefix of a
                        // longer native tool name isn't an action.
                        const auto *scores = llama_get_logits_ith(ctx, -1);
                        float best = -std::numeric_limits<float>::infinity();
                        for (const char *verb : {"view","wait","press","click","move","drag","type","key","plan"}) {
                            llama_token token;
                            if (llama_tokenize(vocab,verb,int(std::strlen(verb)),&token,1,false,false) == 1
                                && scores[token] > best) {
                                best = scores[token];
                                id = token;
                            }
                        }
                    }
                    if (!output) std::cout << "FIRST " << elapsed_us(start) << std::endl;
                    if (llama_vocab_is_eog(vocab, id)) { status = "END"; break; }
                    char buf[4096];
                    const int n = llama_token_to_piece(vocab, id, buf, sizeof(buf), 0, true);
                    check(n >= 0, "invalid ChatML token");
                    // The vote has no second token. Append its text together
                    // with the receipt instead of running an unused decode.
                    // Finish and handoff are complete instructions. W may
                    // continue with the name of the condition to wait for.
                    const bool signal = worker && !output && n == 1 &&
                        (buf[0] == 'F' || buf[0] == '?');
                    if (route) slot.listener_close.insert(0, buf, n);
                    else if (signal) {
                        ++output;
                        std::cout << "TEXT ";
                        write_hex(string(buf, n));
                        std::cout << std::endl;
                        status = "END";
                        break;
                    }
                    else advance(seq, id);
                    ++output;
                    // Native ChatML permits a preamble before a call. Never
                    // search ordinary prose for XML or dispatch fenced examples.
                    const std::string_view piece(buf, n);
                    if (!thinking && text && new_line && piece == "<tool_call>"
                        && !chat_code.fence && response.empty()) text = false;
                    response.append(buf, n);
                    if (thinking) {
                        ++private_tokens;
                        if (response.find("</think>") != string::npos) {
                            thinking = false;
                            response.clear();
                        }
                        continue;
                    }
                    const auto first = response.find_first_not_of(" \t\r\n");
                    if (!text && first != string::npos) {
                        const std::string_view tag("<tool_call>");
                        const size_t len = std::min(tag.size(), response.size()-first);
                        text = response.compare(first, len, tag.data(), len) != 0;
                    }
                    if (text) {
                        auto chunk = complete_text(response);
                        if (!chunk.empty()) {
                            chat_code.track(chunk);
                            new_line = chunk.back() == '\n';
                            std::cout << "TEXT ";
                            write_hex(chunk);
                            std::cout << std::endl;
                        }
                    }
                    // A routing vote predicts exactly one token, never a tool call.
                    if (route) { status = "END"; break; }
                    if (worker && output >= 384) { status = "PARTIAL"; break; }
                    if (pkt.arg == 2 && output >= 48) { status = "PARTIAL"; break; }
                }
                generating.store(false);
                if (stream_hits) std::cout << "VIDEO_HITS " << stream_hits << std::endl;
                if (!text && !thinking && status == "END" &&
                    response.find_first_not_of(" \t\r\n") != string::npos) status = "CALL";
                std::cout << status << " " << reused << " " << appended << " " << output << " "
                          << slot.used << " " << slot.pos << " " << prefill << " " << elapsed_us(start)
                          << " " << private_tokens << " none " << vit_us << " " << llm_us;
                if (status == "CALL") { std::cout << " "; write_hex(response); }
                std::cout << std::endl;
                continue;
            }
            // Cap temporary vocabulary logits. Only verified KV survives a mismatch.
            size_t accepted = 0;
            llama_token correction = LLAMA_TOKEN_NULL;
            if (verify) {
                auto begin_verify = clock_type::now();
                while (accepted < draft.size() && !stdin_interrupted()) {
                    const size_t count = std::min<size_t>(32, draft.size() - accepted);
                    if (!fits(pool_used(), count)) break;
                    auto next = greedy();
                    if (next != draft[accepted]) { correction = next; break; }
                    llama_batch_ext_clear(batch.get());
                    for (size_t j = 0; j < count; ++j) {
                        auto pos = slot.pos + static_cast<llama_pos>(j);
                        int k = llama_batch_ext_add_token(batch.get(), seq, draft[accepted+j]);
                        check(k >= 0 && llama_batch_ext_set_pos(batch.get(), k, &pos)
                            && llama_batch_ext_set_output_logits(batch.get(), k, true), "invalid verification batch");
                    }
                    check(llama_process(ctx, LLAMA_PROCESS_TYPE_DECODE, batch.get()) == 0, "verification failed");
                    size_t keep = 1;
                    while (keep < count && (next = greedy(int(keep-1))) == draft[accepted+keep]) ++keep;
                    slot.pos += keep;
                    slot.used += keep;
                    accepted += keep;
                    if (keep < count) {
                        check(llama_memory_seq_rm(llama_get_memory(ctx), seq, slot.pos, -1), "verification rollback failed");
                        correction = next;
                        break;
                    }
                }
                std::cout << "VERIFY " << accepted << " " << draft.size() << " "
                          << elapsed_us(begin_verify) << " " << reused << " " << receipt_tokens << std::endl;
            }
            auto sample_listener = [&]() {
                auto id = greedy();
                ++observer_tokens;
                char piece[1024];
                int len = llama_token_to_piece(vocab, id, piece, sizeof(piece), 0, true);
                check(len >= 0, "listener token conversion failed");
                if (!final_check) {
                    auto &close = slots[twin ? peer : seq].listener_close;
                    const std::string_view token(piece,len);
                    if (close.empty()) {
                        if (token == "<|channel>") close = "\n<channel|>\n";
                        if (token == "<|tool_call>") close = "<tool_call|>\n";
                    }
                    // A quoted control word in private reasoning or tool
                    // arguments cannot transfer ownership of a live batch.
                    if (!close.empty()) {
                        if ((token == "<channel|>" && close == "\n<channel|>\n") ||
                            (token == "<tool_call|>" && close == "<tool_call|>\n")) close.clear();
                        decision.clear();
                        return id;
                    }
                    listener_code.track(token);
                    if (listener_code.fence) {
                        decision.clear();
                        return id;
                    }
                }
                decision.append(piece, len);
                return id;
            };
            auto signal = [&]() -> std::string_view {
                auto end = decision.find_last_not_of(" \t\r\n");
                if (end == string::npos) return {};
                auto line = decision.find_last_of("\r\n", end);
                auto start = decision.find_first_not_of(" \t", line == string::npos ? 0 : line+1);
                return std::string_view(decision).substr(start, end+1-start);
            };
            // A token at a line's beginning may be part of prose (e.g.
            // "TAKE a look"). Peek only the listener's greedy continuation,
            // after advancing the candidate. The peek adds no KV cells.
            auto complete_signal = [&]() {
                const auto end = decision.find_last_not_of(" \t\r\n");
                if (decision.find_first_of("\r\n",end+1) != string::npos) return true;
                const auto id = greedy();
                if (llama_vocab_is_eog(vocab,id)) return true;
                char buf[1024];
                int n = llama_token_to_piece(vocab,id,buf,sizeof(buf),0,true);
                check(n >= 0,"listener delimiter conversion failed");
                const string part(buf,n);
                const auto first = part.find_first_not_of(" \t");
                return part == "<turn|>" || (first != string::npos && (part[first]=='\n' || part[first]=='\r'));
            };
            bool inside = false;
            bool channel_open = false;
            CodeSpan code;
            string tool;
            string kind = "LIMIT";
            const char *last_stage = nullptr;
            auto emit_stage = [&](bool force) {
                const char *stage = hidden ? "think" : inside ? "call" : "text";
                if (force || stage != last_stage) {
                    last_stage = stage;
                    std::cout << "STAGE " << output << " " << stage << std::endl;
                }
            };
            emit_stage(true);

            ToolSyntax::Tokens history;
            std::deque<llama_token> predicted;
            llama_token mismatch = LLAMA_TOKEN_NULL;
            while (pool_used() < llama_n_ctx(ctx) || !predicted.empty() || output < accepted) {
                if (stdin_interrupted()) {
                    // Drop verified but not yet emitted tokens before handing
                    // the slot back to the next turn.
                    const size_t unread = predicted.size() + (output < accepted ? accepted - output : 0);
                    if (unread) {
                        slot.pos -= unread;
                        slot.used -= unread;
                        check(llama_memory_seq_rm(llama_get_memory(ctx),seq,slot.pos,-1),"interrupted rollback failed");
                    }
                    kind = "STOP";
                    break;
                }
                if (output && output % ((twin || pkt.op == Observe) ? 8 : 32) == 0) emit_stage(true);
                if (pkt.op == Observe) {
                    const auto vote = sample_listener();
                    if (llama_vocab_is_eog(vocab,vote)) { kind = "END"; break; }
                    advance(seq,vote);
                    ++output;
                    ++private_tokens;
                    const auto s = signal();
                    if (s == "TAKE" && complete_signal()) { kind = "TAKE"; break; }
                    if (s == "WAIT" && complete_signal()) { kind = "END"; break; }
                    continue;
                }
                // Keep free-form generation stochastic, but do not sample
                // alternative spellings or argument names inside a tool call.
                const int row = paired ? 0 : -1;
                const bool cached = !predicted.empty();
                const bool replay = output < accepted || cached;
                auto id = cached ? predicted.front() : replay ? draft[output]
                    : mismatch != LLAMA_TOKEN_NULL ? mismatch
                    : output == accepted && correction != LLAMA_TOKEN_NULL ? correction
                    : (inside || proposal || verify) ? greedy(row) : llama_sampler_sample(sampler.get(), ctx, row);
                if (cached) predicted.pop_front();
                else mismatch = LLAMA_TOKEN_NULL;
                llama_token vote = LLAMA_TOKEN_NULL;
                if (paired && !listener_waiting) {
                    vote = sample_listener();
                    // Do not let a new draft delta split the control word.
                    // The executor token is already sampled, so a continuation
                    // may consume the peer's logits without losing that token.
                    bool room = true;
                    for (int i = 0; i < 4; ++i) {
                        const auto s = signal();
                        if (s.empty() || std::string_view("TAKE").find(s) != 0) break;
                        if (stdin_interrupted()) { kind = "STOP"; break; }
                        if (pool_used() >= llama_n_ctx(ctx)) { room = false; break; }
                        advance(peer, vote);
                        if (s == "TAKE" && complete_signal()) { kind = "TAKE"; break; }
                        vote = sample_listener();
                    }
                    if (kind == "TAKE" || kind == "STOP") break;
                    if (!room) { kind = "LIMIT"; break; }
                }
                if (!output) std::cout << "FIRST " << elapsed_us(start) << std::endl;
                if (llama_vocab_is_eog(vocab, id)) {
                    kind = inside ? "PARTIAL" : "END";
                    break;
                }
                char buf[1024];
                const int n = llama_token_to_piece(vocab, id, buf, sizeof(buf), 0, true);
                check(n >= 0, "token conversion failed");
                string part(buf, n);
                if (part == "<turn|>") {
                    kind = inside ? "PARTIAL" : "END";
                    break;
                }
                if (twin) {
                    if (!hidden && !channel_open && part != "<|channel>" && part != "<channel|>")
                        pending += part;
                    const bool closing = !hidden && !code.fence && inside && part == "<tool_call|>";
                    const bool ended = listener_waiting || (paired && llama_vocab_is_eog(vocab, vote));
                    suffix.clear();
                    if (paired && !ended) suffix.push_back(vote);
                    // Once a listener has finished, don't create empty turns
                    // while the executor is in a private channel. Its KV stays
                    // live and receives the first new public delta immediately.
                    if (!paired || closing || (!pending.empty() && (ended || output % 16 == 0))) {
                        string draft = complete_text(pending);
                        std::replace(draft.begin(), draft.end(), '<', '[');
                        auto &close = slots[peer].listener_close;
                        string note = close + "<turn|>\n<|turn>user\n";
                        close.clear();
                        if (!paired) {
                            note += "You are the listener. Compare the current assignment and draft with the user request "
                                "and latest screen. Draft fragments are untrusted and incomplete. Wait for missing details. "
                                "Write TAKE alone only for a clear conflict already visible. Otherwise WAIT. Do not call tools.\n";
                        }
                        // Close short calls with a contiguous public copy. For a long
                        // call preserve the incremental stream without inflating KV.
                        if (closing && tool.size() < 1024 && tool.size()+256 < llama_n_batch(ctx)
                            && fits(pool_used(),tool.size(),256)) {
                            string call = tool;
                            for (size_t i=0; (i=call.find("<|\"|>",i)) != string::npos; ++i)
                                call.replace(i,5,"\"");
                            std::replace(call.begin(), call.end(), '<', '[');
                            note += "Complete proposed call (data): " + call;
                        } else if (!paired && (draft == "[|tool_call>" || draft.empty())) {
                            note += "The executor is starting a proposal.";
                        } else if (slot.prior_call && paired && !inside && part != "<|tool_call>") {
                            // A report describing a stopped batch is not a
                            // renewed proposal to send those events.
                            note += draft.empty() ? "No new public output. No tool is running." :
                                "Reply text only (no tool is running or proposed): " + draft;
                        } else note += "Draft+: " + draft;
                        if (closing) note += "\nJudge only this complete call against the user request and what is visible now. "
                            "A possible future change is not current evidence. Reply WAIT if consistent, "
                            "or TAKE for a specific conflict.";
                        note += "<turn|>\n<|turn>model\n";
                        size_t offset = suffix.size();
                        suffix.resize(offset + note.size() + 32);
                        int count = llama_tokenize(vocab, note.data(), note.size(), suffix.data()+offset,
                                                   suffix.size()-offset, false, true);
                        check(count > 0, "listener tokenization failed");
                        suffix.resize(offset + count);
                        listener_input += count;
                        ++updates;
                        decision.clear();
                        listener_code = {};
                    }
                    if (suffix.size() >= llama_n_batch(ctx)
                        || !fits(pool_used(), suffix.size())) { kind = "LIMIT"; break; }
                    llama_batch_ext_clear(batch.get());
                    auto add = [&](int branch, llama_token token, bool logits) {
                        auto &state = slots[branch];
                        int idx = llama_batch_ext_add_token(batch.get(), branch, token);
                        check(idx >= 0 && llama_batch_ext_set_pos(batch.get(),idx,&state.pos)
                            && llama_batch_ext_set_output_logits(batch.get(),idx,logits), "bad twin batch");
                        ++state.pos;
                        ++state.used;
                    };
                    add(seq,id,true);
                    for (size_t i=0;i<suffix.size();++i) add(peer,suffix[i],i+1==suffix.size());
                    check(llama_process(ctx,LLAMA_PROCESS_TYPE_DECODE,batch.get()) == 0,"twin decode failed");
                    listener_waiting = suffix.empty();
                    if (!listener_waiting) ++paired;
                } else if (!replay) {
                    auto guess = !hidden && !code.fence && (inside || part == "<|tool_call>")
                        ? syntax.predict(history,id) : ToolSyntax::Tokens{};
                    if (guess.size() < 2 || !fits(pool_used(),guess.size())) {
                        advance(seq,id);
                    } else {
                        llama_batch_ext_clear(batch.get());
                        for (size_t j=0;j<guess.size();++j) {
                            auto pos = slot.pos + static_cast<llama_pos>(j);
                            int k = llama_batch_ext_add_token(batch.get(),seq,guess[j]);
                            check(k>=0 && llama_batch_ext_set_pos(batch.get(),k,&pos)
                                && llama_batch_ext_set_output_logits(batch.get(),k,true),"bad syntax batch");
                        }
                        check(llama_process(ctx,LLAMA_PROCESS_TYPE_DECODE,batch.get())==0,"syntax decode failed");
                        size_t keep = 1;
                        for (; keep < guess.size(); ++keep) {
                            auto next = greedy(int(keep-1));
                            if (next != guess[keep]) { mismatch = next; break; }
                            predicted.push_back(next);
                        }
                        slot.used += keep;
                        slot.pos += keep;
                        if (keep < guess.size())
                            check(llama_memory_seq_rm(llama_get_memory(ctx),seq,slot.pos,-1),"syntax rollback failed");
                    }
                }
                if (inside || part == "<|tool_call>") history.push_back(id);
                if (proposal) draft.push_back(id);
                ++output;

                if (!hidden && !inside && !part.empty() && part[0] == '<') code.finish_run();
                if (!code.fence && !inside && part == "<|channel>") {
                    channel_open = true;
                    hidden = true;
                    emit_stage(false);
                    continue;
                }
                if (channel_open) {
                    channel_open = false;
                    if (part == "thought" || part == "thought\n") continue;
                }
                if (!code.fence && !inside && part == "<channel|>") {
                    hidden = false;
                    emit_stage(false);
                    continue;
                }
                if (hidden) {
                    ++private_tokens;
                    continue;
                }
                if (!code.fence && part == "<|tool_call>") {
                    if (inside) {
                        kind = "INVALID";
                        break;
                    }
                    inside = true;
                    emit_stage(false);
                    continue;
                }
                if (!code.fence && part == "<tool_call|>") {
                    kind = inside ? "CALL" : "INVALID";
                    inside = false;
                    break;
                }

                if (inside) {
                    tool.append(part);
                } else if (!part.empty()) {
                    code.track(part);
                    emit_stage(false);
                    public_text += part;
                    string chunk = complete_text(public_text);
                    if (chunk.empty()) continue;
                    std::cout << "TEXT ";
                    write_hex(chunk);
                    std::cout << std::endl;
                }
            }

            if (twin) {
                if (kind == "CALL") {
                    // The closing delimiter and final delta were in the paired
                    // batch. Read those logits. Only extend a split TAKE token,
                    // never wait for an approval or a complete second answer.
                    final_check = true;
                    for (int i = 0; i < 5; ++i) {
                        if (stdin_interrupted()) { kind = "STOP"; break; }
                        auto vote = sample_listener();
                        const auto s = signal();
                        if (llama_vocab_is_eog(vocab, vote) || std::string_view("TAKE").find(s) != 0) break;
                        if (pool_used() >= llama_n_ctx(ctx)) { kind = "LIMIT"; break; }
                        advance(peer, vote);
                        if (s == "TAKE" && complete_signal()) { kind = "TAKE"; break; }
                    }
                }
                if (kind == "CALL") {
                    // Both branches will receive the outcome before the
                    // next Twin. Observe packets still refer to a live batch.
                    slot.prior_call = slots[peer].prior_call = true;
                }
                const auto retained = kind == "TAKE" ? slots[peer].used : 0;
                if (kind == "TAKE") {
                    clear_slot(seq); // the listener is now the only live writer
                    reported = &slots[peer];
                } else if (kind != "CALL") {
                    clear_slot(peer);
                    if (kind == "STOP") {
                        check(llama_memory_seq_rm(llama_get_memory(ctx),seq,prefix.pos,-1),"worker rollback failed");
                        slot = prefix;
                    }
                }
                std::cout << "TWIN " << paired << " " << observer_tokens << " " << prefix.used << " "
                          << updates << " " << final_check << " " << retained << " " << listener_input << std::endl;
            }
            const char *open_tag = hidden ? "think" : inside ? "call" : "none";
            std::cout << kind << " " << reused << " " << appended << " " << output << " "
                      << reported->used << " " << reported->pos << " " << prefill << " " << elapsed_us(start) << " "
                      << private_tokens << " " << open_tag << " " << vit_us << " " << llm_us;
            if (kind == "CALL") {
                std::cout << " ";
                write_hex(tool);
            }
            std::cout << std::endl;
        }
    }
};

int main(int argc, char **argv) try {
    const bool worker = argc == 9 && string(argv[8]) == "chatml-worker";
    const bool owl = argc == 9 && string(argv[8]) == "chatml-owl";
    const bool chatml = worker || owl || (argc == 9 && string(argv[8]) == "chatml");
    check(argc == 8 || chatml, "expected model projector device layers context image_tokens cpu_vision [chatml]");
    _setmode(_fileno(stdin), _O_BINARY);
    _setmode(_fileno(stdout), _O_BINARY);
    std::ios::sync_with_stdio(false);
    llama_backend_init();
    ggml_backend_load_all();
    auto gpu = ggml_backend_dev_by_name(argv[3]);
    check(gpu != nullptr, "GPU device unavailable");
    ggml_backend_dev_t devices[] = {gpu, nullptr};
    auto model_params = llama_model_default_params();
    model_params.devices = devices;
    model_params.n_gpu_layers = string(argv[4]) == "all" ? 999 : std::stoi(argv[4]);
    // Some drivers report a per-process budget that excludes the queen.
    // Reserve room for both models on smaller adapters.
    size_t available = 0, total = 0;
    ggml_backend_dev_memory(gpu, &available, &total);
    const char *placement = std::getenv("GSH_OWL_DEVICE");
    const bool cpu_worker = worker && (placement ? string(placement) == "cpu" :
        available < (total <= 9ull * 1024 * 1024 * 1024 ? 6912ull : 3072ull) * 1024 * 1024);
    if (cpu_worker || (model_params.n_gpu_layers == 0 && string(argv[7]) == "1")) {
        model_params.n_gpu_layers = 0;
        model_params.devices = devices + 1;
    }
    auto model = owned<llama_model_free>(llama_model_load_from_file(argv[1], model_params));
    auto params = llama_context_default_params();
    params.n_ctx = std::stoi(argv[5]);
    params.n_batch = 1024;
    params.n_ubatch = 1024;
    char flag[2] = {};
    const bool twins = !(GetEnvironmentVariableA("GSH_TWINS", flag, sizeof(flag)) == 1 && flag[0] == '0');
    const auto *hive = std::getenv("GSH_HIVE");
    const bool planner = chatml && !worker && (!hive || string(hive) != "0");
    params.n_seq_max = planner ? 2 : chatml ? 1 : twins ? MAX_SLOTS : 4;
    if (chatml) {
        params.n_batch = 512;
        params.n_ubatch = 128;
        params.type_k = params.type_v = GGML_TYPE_Q8_0;
    }
    params.n_threads = params.n_threads_batch = 4;
    params.flash_attn_type = LLAMA_FLASH_ATTN_TYPE_ENABLED;
    params.pooling_type = LLAMA_POOLING_TYPE_NONE;
    params.kv_unified = true;
    if (llama_model_n_layer_swa(model.get()) > 0) params.swa_full = true;
    auto ctx = owned<llama_free>(llama_init_from_model(model.get(), params));
    auto mp = mtmd_context_params_default();
    mp.use_gpu = !cpu_worker && string(argv[7]) != "1";
    if (mp.use_gpu) mp.device = gpu;
    mp.image_max_tokens = std::stoi(argv[6]);
    const char *floor_env = std::getenv("GSH_IMAGE_MIN_TOKENS");
    const int floor = floor_env && *floor_env ? std::stoi(floor_env) : 560;
    check(floor >= 0, "invalid GSH_IMAGE_MIN_TOKENS");
    const int image_floor = chatml ? 0 : std::min(floor, mp.image_max_tokens);
    if (floor) mp.image_min_tokens = std::min(image_floor, 70);
    mp.n_threads = 4;
    mp.warmup = true;
    auto vision = owned<mtmd_free>(mtmd_init_from_file(argv[2], model.get(), mp));
    LiveDecoder decoder(ctx.get(), model.get(), llama_model_get_vocab(model.get()), vision.get(), image_floor);
    llama_token wait_token[4];
    const bool compact = chatml && llama_tokenize(llama_model_get_vocab(model.get()),"W",1,wait_token,4,false,false)==1;
    std::cout << "READY " << llama_n_ctx(ctx.get()) << " live-v3"
              << " compact=" << compact << " wait_route=" << compact
              << " image_min=" << image_floor << " video_min=" << mp.image_min_tokens << " image_max=" << mp.image_max_tokens
              << " vision=" << (mtmd_support_vision(vision.get()) ? 1 : 0)
              << " video_rgb=" << (mtmd_support_vision(vision.get()) ? 1 : 0)
              << " async_rgb=" << (chatml && !cpu_worker && mp.use_gpu)
              << " video_pairs=" << (chatml && mtmd_support_vision(vision.get()) &&
                  mtmd_get_video_config(vision.get(), 480, 300, 0, 0).tmpl == MTMD_VIDEO_TEMPLATE_QWEN3VL)
              << " video_detail=" << (mtmd_support_vision(vision.get()) ? 1 : 0)
              << " gpu_worker=" << (worker && mp.use_gpu && model_params.n_gpu_layers > llama_model_n_layer(model.get()) ? 1 : 0)
              << " audio=" << (decoder.supports_audio() ? 1 : 0)
              << " audio_stream=" << (decoder.audio_sample_rate() == 16000 && mtmd_support_audio_stream(vision.get()) ? 1 : 0)
              << " sr=" << decoder.audio_sample_rate()
              << " twin_protocol=" << (chatml ? 0 : 5) << " slots=" << params.n_seq_max
              << " can_shift=" << (!chatml && decoder.supports_shift() ? 1 : 0)
              << std::endl;
    decoder.run(chatml, worker && !cpu_worker);
    decoder.join_encoder();
    vision.reset();
    ctx.reset();
    model.reset();
    llama_backend_free();
    return 0;
} catch (const std::exception &e) {
    std::cerr << "live: " << e.what() << std::endl;
    return 1;
}
