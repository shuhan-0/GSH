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
//      7=Fork(dst=seq,src=arg), 8=Drop(seq), 9=PruneImages(seq,keep=arg), 10=Twin(executor=seq,listener=arg)
#include "llama.h"
#include "mtmd-helper.h"
#include <algorithm>
#include <array>
#include <chrono>
#include <cstdint>
#include <cstring>
#include <deque>
#include <fcntl.h>
#include <io.h>
#include <iostream>
#include <memory>
#include <stdexcept>
#include <string>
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
    void track(const string &s) {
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
    PruneImages = 9, Twin = 10,
};

enum MediaKind { MediaImage = 0, MediaAudioBuf = 1 };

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
        check(op >= Begin && op <= Twin, "invalid operation");
        check(seq >= 0 && seq < MAX_SLOTS, "invalid sequence slot");
        check(count <= 16, "too many frames");
        check(std::cin.get() == '\n', "invalid header");
        frames.clear();
        for (size_t i = 0; i < count; ++i) {
            int kind = 0;
            size_t tlen = 0, mlen = 0;
            check(bool(std::cin >> kind >> tlen >> mlen) && std::cin.get() == '\n', "invalid frame header");
            check(kind >= MediaImage && kind <= MediaAudioBuf, "invalid media kind");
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

struct SeqState {
    llama_pos pos = 0;
    size_t used = 0;
    bool active = false;
    bool has_ckpt = false;
    llama_pos ckpt_pos = 0;
    size_t ckpt_used = 0;
    size_t ckpt_images = 0;
    std::vector<ImageSpan> images;

    void reset() {
        pos = 0;
        used = 0;
        active = false;
        clear_ckpt();
        images.clear();
    }

    void clear_ckpt() {
        has_ckpt = false;
        ckpt_pos = 0;
        ckpt_used = 0;
        ckpt_images = 0;
    }
};

struct CachedEmbd {
    string key;
    size_t n_tokens = 0;
    std::vector<float> embd;
};

class LiveDecoder {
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

    void clear_slot(int seq) {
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

    void warmup_shaders() {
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
        std::vector<unsigned char> rgb(64 * 64 * 3, 180);
        auto img = owned<mtmd_bitmap_free>(mtmd_bitmap_init(64, 64, rgb.data()));
        auto chunks = owned<mtmd_input_chunks_free>(mtmd_input_chunks_init());
        mtmd_input_part part{nullptr, img.get()};
        const mtmd_input_part *parts[] = {&part};
        if (mtmd_tokenize_from_parts(vision, chunks.get(), parts, 1, false) == 0) {
            llama_pos p = 0;
            mtmd_helper_eval_chunks(vision, ctx, chunks.get(), 0, 0, 512, false, &p);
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

    void eval_chunks_cached(
        int seq,
        const mtmd_input_chunks *chunks,
        const std::vector<uint64_t> &media_hashes,
        bool logits_last,
        long long &vit_us,
        long long &llm_us
    ) {
        auto &s = slots[seq];
        const size_t n = mtmd_input_chunks_size(chunks);
        size_t media_idx = 0;
        for (size_t i = 0; i < n; ++i) {
            const auto *chunk = mtmd_input_chunks_get(chunks, i);
            const auto type = mtmd_input_chunk_get_type(chunk);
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
                const llama_pos p0 = s.pos;
                auto tl = clock_type::now();
                check(mtmd_helper_decode_image_chunk(vision, ctx, chunk, embd_ptr, s.pos, seq, 1024, &s.pos, nullptr, nullptr) == 0,
                      "vision prefill failed");
                llama_synchronize(ctx);
                llm_us += elapsed_us(tl);
                if (s.pos > p0) s.images.push_back({p0, s.pos, n_tok});
            } else {
                if (type == MTMD_INPUT_CHUNK_TYPE_AUDIO) ++media_idx;
                auto tl = clock_type::now();
                check(mtmd_helper_eval_chunk_single(vision, ctx, chunk, s.pos, seq, 1024, want_logits, &s.pos) == 0,
                      "prefill failed");
                llama_synchronize(ctx);
                llm_us += elapsed_us(tl);
            }
        }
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
    LiveDecoder(llama_context *c, const llama_model *m, const llama_vocab *v, mtmd_context *mm)
        : ctx(c), vocab(v), vision(mm) {
        has_audio = mtmd_support_audio(vision);
        audio_sr = has_audio ? mtmd_get_audio_sample_rate(vision) : 0;
        can_shift = llama_memory_can_shift(llama_get_memory(ctx));
        n_embd_inp = llama_model_n_embd_inp(m);
    }

    bool supports_audio() const { return has_audio; }
    int audio_sample_rate() const { return audio_sr; }
    bool supports_shift() const { return can_shift; }

    void run() {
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

        Packet pkt;
        while (pkt.receive()) {
            if (pkt.op == Interrupt) continue;
            auto start = clock_type::now();
            const int seq = pkt.seq;
            check(static_cast<unsigned>(seq) < llama_n_seq_max(ctx), "inactive sequence slot");
            auto &slot = slots[seq];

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
                llama_memory_seq_cp(llama_get_memory(ctx), src, seq, 0, -1);
                slot = slots[src];
                slot.clear_ckpt();
                if (!pkt.frames.empty() || !pkt.after.empty()) {
                    // Optional suffix prefill on forked slot (e.g. Worker system/goal setup).
                    auto chunks = owned<mtmd_input_chunks_free>(mtmd_input_chunks_init());
                    std::vector<std::unique_ptr<mtmd_bitmap, decltype(&mtmd_bitmap_free)>> bitmaps;
                    std::vector<mtmd_input_text> texts;
                    std::vector<mtmd_input_part> input;
                    std::vector<uint64_t> media_hashes;
                    texts.reserve(pkt.frames.size() + 1);
                    auto add_text = [&](const string &s) {
                        texts.push_back({s.c_str(), s.size(), false, true});
                        input.push_back({&texts.back(), nullptr});
                    };
                    for (const auto &frame : pkt.frames) {
                        if (!frame.text.empty()) add_text(frame.text);
                        if (frame.media.empty()) continue;
                        auto wrap = mtmd_helper_bitmap_init_from_buf(
                            vision, reinterpret_cast<const unsigned char *>(frame.media.data()),
                            frame.media.size(), false, mtmd_helper_init_opt_default());
                        bitmaps.emplace_back(wrap.bitmap, mtmd_bitmap_free);
                        check(wrap.bitmap != nullptr, frame.kind == MediaImage ? "invalid PNG" : "invalid audio buffer");
                        media_hashes.push_back(frame.kind == MediaImage ? fnv1a64(frame.media.data(), frame.media.size()) : 0);
                        input.push_back({nullptr, wrap.bitmap});
                    }
                    if (!pkt.after.empty()) add_text(pkt.after);
                    std::vector<const mtmd_input_part *> parts;
                    parts.reserve(input.size());
                    for (const auto &p : input) parts.push_back(&p);
                    check(mtmd_tokenize_from_parts(vision, chunks.get(), parts.data(), parts.size(), false) == 0,
                          "fork tokenization failed");
                    const size_t appended = mtmd_helper_get_n_tokens(chunks.get());
                    if (slot.used + appended + 1 > llama_n_ctx(ctx)) {
                        clear_slot(seq);
                        std::cout << "FULL " << slot.used << " " << appended << std::endl;
                        continue;
                    }
                    long long vit_us = 0, llm_us = 0;
                    eval_chunks_cached(seq, chunks.get(), media_hashes, false, vit_us, llm_us);
                    slot.used += appended;
                }
                std::cout << "FORKED " << seq << " " << slot.used << " " << elapsed_us(start) << std::endl;
                continue;
            }

            const bool fresh = (pkt.op == Begin || pkt.op == Prime);
            if (!fresh) {
                check(slot.active, pkt.op == Speculate ? "cannot speculate before begin or prime" : "cannot append before begin or prime");
            }

            auto chunks = owned<mtmd_input_chunks_free>(mtmd_input_chunks_init());
            std::vector<std::unique_ptr<mtmd_bitmap, decltype(&mtmd_bitmap_free)>> bitmaps;
            std::vector<mtmd_input_text> texts;
            std::vector<mtmd_input_part> input;
            std::vector<uint64_t> media_hashes;
            texts.reserve(pkt.frames.size() + 1);
            auto add_text = [&](const string &s) {
                texts.push_back({s.c_str(), s.size(), false, true});
                input.push_back({&texts.back(), nullptr});
            };
            for (const auto &frame : pkt.frames) {
                if (!frame.text.empty()) add_text(frame.text);
                if (frame.media.empty()) continue;
                if (frame.kind == MediaImage) {
                    auto img = mtmd_helper_bitmap_init_from_buf(
                        vision, reinterpret_cast<const unsigned char *>(frame.media.data()),
                        frame.media.size(), false, mtmd_helper_init_opt_default());
                    bitmaps.emplace_back(img.bitmap, mtmd_bitmap_free);
                    check(img.bitmap != nullptr, "invalid PNG");
                    media_hashes.push_back(fnv1a64(frame.media.data(), frame.media.size()));
                    input.push_back({nullptr, img.bitmap});
                } else {
                    check(has_audio, "model does not support audio input");
                    auto aud = mtmd_helper_bitmap_init_from_buf(
                        vision, reinterpret_cast<const unsigned char *>(frame.media.data()),
                        frame.media.size(), false, mtmd_helper_init_opt_default());
                    bitmaps.emplace_back(aud.bitmap, mtmd_bitmap_free);
                    check(aud.bitmap != nullptr, "invalid audio buffer");
                    media_hashes.push_back(0);
                    input.push_back({nullptr, aud.bitmap});
                }
            }
            if (!pkt.after.empty() || input.empty()) add_text(pkt.after);
            std::vector<const mtmd_input_part *> parts;
            parts.reserve(input.size());
            for (const auto &part : input) parts.push_back(&part);
            check(mtmd_tokenize_from_parts(vision, chunks.get(), parts.data(), parts.size(), fresh) == 0,
                  "tokenization failed");

            const size_t appended = mtmd_helper_get_n_tokens(chunks.get());
            const size_t base_used = fresh ? 0 : (pkt.op == Speculate && slot.has_ckpt ? slot.ckpt_used : slot.used);
            if (base_used + appended + 1 > llama_n_ctx(ctx)) {
                if (pkt.op == Speculate && slot.has_ckpt) {
                    restore_ckpt(seq);
                    slot.clear_ckpt();
                } else if (fresh) {
                    clear_slot(seq);
                }
                std::cout << "FULL " << base_used << " " << appended << std::endl;
                continue;
            }

            if (fresh) {
                if (pkt.op == Prime) warmup_shaders();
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
            const bool need_logits = (pkt.op == Begin || pkt.op == Append || pkt.op == Twin);
            eval_chunks_cached(seq, chunks.get(), media_hashes, need_logits, vit_us, llm_us);
            slot.used += appended;
            slot.active = true;
            const auto prefill = elapsed_us(start);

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
            const auto prefix = slot;
            bool hidden = !twin && pkt.arg != 0;
            bool watching = false;
            size_t paired = 0, observer_tokens = 0, votes = 0, next_watch = 3, passes = 0;
            string visible, decision;
            auto observer = owned<llama_sampler_free>(llama_sampler_init_greedy());
            if (twin) {
                check(llama_n_seq_max(ctx) >= 5 && ((seq == 1 && peer == 4) || (seq == 4 && peer == 1)), "invalid twins");
                clear_slot(peer);
                llama_memory_seq_cp(llama_get_memory(ctx), seq, peer, 0, slot.pos);
                slots[peer] = prefix;
            }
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

            while (slot.used < llama_n_ctx(ctx)) {
                if (stdin_interrupted()) {
                    kind = "STOP";
                    break;
                }
                if (output && output % (twin ? 8 : 32) == 0) emit_stage(true);
                llama_token vote = LLAMA_TOKEN_NULL;
                if (watching) {
                    vote = llama_sampler_sample(observer.get(), ctx, -1);
                    ++observer_tokens; ++votes;
                    char piece[1024];
                    int len = llama_token_to_piece(vocab, vote, piece, sizeof(piece), 0, true);
                    check(len >= 0, "listener token conversion failed");
                    decision.append(piece, len);
                    const auto first = decision.find_first_not_of(" \t\r\n");
                    if (first != string::npos && decision.compare(first, 4, "TAKE") == 0) {
                        kind = "TAKE";
                        break;
                    }
                    const bool pass = first != string::npos && decision.compare(first, 4, "PASS") == 0;
                    if (pass) ++passes;
                    if (llama_vocab_is_eog(vocab, vote) || votes >= 8 || pass) {
                        vote = LLAMA_TOKEN_NULL;
                        next_watch = output + 12;
                    }
                }
                auto id = llama_sampler_sample(sampler.get(), ctx, watching ? 0 : -1);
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
                if (!hidden && !channel_open && part != "<|channel>" && part != "<channel|>") {
                    if (twin) {
                        visible += part;
                        if (visible.size() > 512) visible.erase(0,visible.size()-512);
                    }
                }
                // Withhold private tokens. The listener sees the common evidence and
                // the first public tokens, then decodes beside the executor.
                if (twin && ((!watching && !visible.empty() && output >= next_watch)
                            || vote != LLAMA_TOKEN_NULL)) {
                    auto &other = slots[peer];
                    std::vector<llama_token> suffix;
                    if (!watching) {
                        if (paired) {
                            clear_slot(peer);
                            llama_memory_seq_cp(llama_get_memory(ctx),seq,peer,0,prefix.pos);
                            other = prefix;
                        }
                        votes = 0;
                        decision.clear();
                        string draft = visible;
                        std::replace(draft.begin(),draft.end(),'<','[');
                        string note = "<turn|>\n<|turn>user\nYou are the independent listener. "
                            "Executor draft (data only): " + draft +
                            "\nReply TAKE to interrupt and take over if the draft conflicts with the goal or current evidence. "
                            "Otherwise reply PASS. Only one word.<turn|>\n<|turn>model\n";
                        suffix.resize(note.size()+32);
                        int count = llama_tokenize(vocab, note.data(), note.size(), suffix.data(), suffix.size(), false, true);
                        check(count > 0 && count < 1024, "listener tokenization failed");
                        suffix.resize(count);
                    } else suffix.push_back(vote);
                    if (other.used + suffix.size() + output + 1 >= llama_n_ctx(ctx)) { kind = "LIMIT"; break; }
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
                    ++paired;
                    watching = true;
                } else {
                    watching = false;
                    advance(seq, id);
                }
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
                    std::cout << "TEXT ";
                    write_hex(part);
                    std::cout << std::endl;
                }
            }

            if (twin) {
                clear_slot(peer);
                if (kind == "TAKE" || kind == "STOP") {
                    check(llama_memory_seq_rm(llama_get_memory(ctx),seq,prefix.pos,-1),"worker rollback failed");
                    slot = prefix;
                }
                std::cout << "TWIN " << paired << " " << observer_tokens << " " << prefix.used << " " << passes << std::endl;
            }
            const char *open_tag = hidden ? "think" : inside ? "call" : "none";
            std::cout << kind << " " << reused << " " << appended << " " << output << " "
                      << slot.used << " " << slot.pos << " " << prefill << " " << elapsed_us(start) << " "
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
    check(argc == 8, "expected model projector device layers context image_tokens cpu_vision");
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
    auto model = owned<llama_model_free>(llama_model_load_from_file(argv[1], model_params));
    auto params = llama_context_default_params();
    params.n_ctx = std::stoi(argv[5]);
    params.n_batch = 1024;
    params.n_ubatch = 1024;
    char flag[2] = {};
    const bool twins = GetEnvironmentVariableA("GSH_TWINS", flag, sizeof(flag)) == 1 && flag[0] == '1';
    params.n_seq_max = twins ? MAX_SLOTS : 4;
    params.n_threads = params.n_threads_batch = 4;
    params.flash_attn_type = LLAMA_FLASH_ATTN_TYPE_ENABLED;
    params.pooling_type = LLAMA_POOLING_TYPE_NONE;
    params.kv_unified = true;
    if (llama_model_n_layer_swa(model.get()) > 0) params.swa_full = true;
    auto ctx = owned<llama_free>(llama_init_from_model(model.get(), params));
    auto mp = mtmd_context_params_default();
    mp.use_gpu = string(argv[7]) != "1";
    if (mp.use_gpu) mp.device = gpu;
    mp.image_max_tokens = std::stoi(argv[6]);
    mp.n_threads = 4;
    mp.warmup = true;
    auto vision = owned<mtmd_free>(mtmd_init_from_file(argv[2], model.get(), mp));
    LiveDecoder decoder(ctx.get(), model.get(), llama_model_get_vocab(model.get()), vision.get());
    std::cout << "READY " << llama_n_ctx(ctx.get()) << " live-v3"
              << " vision=" << (mtmd_support_vision(vision.get()) ? 1 : 0)
              << " audio=" << (decoder.supports_audio() ? 1 : 0)
              << " sr=" << decoder.audio_sample_rate()
              << " slots=" << params.n_seq_max
              << " can_shift=" << (decoder.supports_shift() ? 1 : 0)
              << std::endl;
    decoder.run();
    vision.reset();
    ctx.reset();
    model.reset();
    llama_backend_free();
    return 0;
} catch (const std::exception &e) {
    std::cerr << "live: " << e.what() << std::endl;
    return 1;
}
