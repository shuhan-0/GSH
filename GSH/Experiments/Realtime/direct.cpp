// A resident, single-sequence llama.cpp decoder. The host only supplies
// observations and executes complete commands. No HTTP or chat history replay.
#include "llama.h"
#include "mtmd-helper.h"
#include <algorithm>
#include <chrono>
#include <cmath>
#include <deque>
#include <fcntl.h>
#include <io.h>
#include <iostream>
#include <memory>
#include <stdexcept>
#include <string>
#include <vector>

using clock_type = std::chrono::steady_clock;
using std::string;
static void check(bool ok, const char *message) {
    if (!ok) throw std::runtime_error(message);
}
#include "action-lora.hpp"
template<auto free_fn, class T> auto owned(T *ptr) {
    check(ptr != nullptr, "initialization failed");
    return std::unique_ptr<T, decltype(free_fn)>(ptr, free_fn);
}
static string bytes(size_t n) {
    string value(n, '\0');
    check(bool(std::cin.read(value.data(), n)), "truncated packet");
    return value;
}
static long long elapsed(clock_type::time_point start) {
    return std::chrono::duration_cast<std::chrono::microseconds>(clock_type::now() - start).count();
}

// A packet consists of a pre-image string, raw PNG bytes, a post-image
// string and a grammar. Empty grammar keeps the previous one. All lengths
// are bytes. The reviewer borrows the one live sequence while GSH runs.
// The saved plan must outlive that review, including all recurrent layers.
enum Operation { Append=0, Begin=1, SavePlan=2, RestorePlan=3, Review=4, AppendStep=5,
                 RestoreWindow=6, AppendWindow=7, ReviewWindow=8 };
struct Frame { string text, png; };
struct Injection {
    int operation;
    size_t budget,think;
    int action;
    string after, grammar;
    std::vector<Frame> frames;
    bool receive() {
        size_t a,b,c,d;
        if (!(std::cin >> operation >> budget >> a >> b >> c >> d)) return false;
        check(operation>=Append && operation<=ReviewWindow,"invalid operation");
        size_t count=0;
        if (operation>=RestoreWindow) check(bool(std::cin>>count)&&count<=32,"invalid replay count");
        check(bool(std::cin>>think>>action)&&think<=65536&&action>=0&&action<=2,"invalid decode options");
        check(std::cin.get() == '\n', "invalid header");
        frames.clear();
        for (size_t i=0;i<count;++i) {
            size_t text,png;
            check(bool(std::cin>>text>>png)&&std::cin.get()=='\n',"invalid replay frame");
            frames.push_back({bytes(text),bytes(png)});
        }
        frames.push_back({bytes(a),bytes(b)});
        after=bytes(c); grammar=bytes(d);
        return true;
    }
};

struct Plan {
    std::vector<uint8_t> metadata;
    llama_pos position=0;
    size_t used=0;
    // The device owns the tensors. A new save invalidates the previous one.
    // PARTIAL_ONLY would leave the full attention layers from another step.
    static constexpr auto flags=LLAMA_STATE_SEQ_FLAGS_ON_DEVICE;
    void save(llama_context *ctx,llama_pos pos,size_t count) {
        const auto size=llama_state_seq_get_size_ext(ctx,0,flags);
        metadata.resize(size);
        auto n=llama_state_seq_get_data_ext(ctx,metadata.data(),size,0,flags);
        check(n>0&&n<=size,"plan snapshot failed");
        metadata.resize(n);
        position=pos;
        used=count;
    }
    void restore(llama_context *ctx) const {
        check(!metadata.empty(),"missing plan snapshot");
        auto n=llama_state_seq_set_data_ext(ctx,metadata.data(),metadata.size(),0,flags);
        check(n==metadata.size(),"plan restore failed");
    }
};

class Decoder {
    llama_context *ctx;
    const llama_vocab *vocab;
    mtmd_context *vision;
    std::unique_ptr<llama_sampler, decltype(&llama_sampler_free)> sampler{nullptr,llama_sampler_free};
    llama_pos position=0;
    size_t used=0;
    std::vector<llama_token_data> scores;
    ActionLoRA lora;
    // Reuse only the model's own projected pixels, before position and
    // attention. Re-evaluate all text and image positions under the new plan.
    struct Projection { string id; std::vector<float> pixels; };
    std::deque<Projection> images;
    size_t evaluate_window(const mtmd_input_chunks *chunks) {
        size_t hits=0;
        const size_t n=mtmd_input_chunks_size(chunks);
        for(size_t i=0;i<n;++i) {
            const auto *part=mtmd_input_chunks_get(chunks,i);
            const auto *id=mtmd_input_chunk_get_id(part);
            if(mtmd_input_chunk_get_type(part)!=MTMD_INPUT_CHUNK_TYPE_IMAGE||!id||!*id) {
                check(mtmd_helper_eval_chunk_single(vision,ctx,part,position,0,512,i+1==n,&position)==0,
                      "window prefill failed");
                continue;
            }
            const size_t size=mtmd_input_chunk_get_n_tokens(part)*llama_model_n_embd_inp(llama_get_model(ctx));
            auto cached=std::find_if(images.begin(),images.end(),[&](const Projection &p){
                return p.id==id&&p.pixels.size()==size;
            });
            if(cached==images.end()){
                check(mtmd_encode_chunk(vision,part)==0,"image projection failed");
                const float *data=mtmd_get_output_embd(vision);
                check(data!=nullptr,"missing image projection");
                if(images.size()>=8)images.pop_front();
                images.push_back({id,std::vector<float>(data,data+size)});
                cached=std::prev(images.end());
            }else ++hits;
            check(mtmd_helper_decode_image_chunk(vision,ctx,part,cached->pixels.data(),position,0,
                  512,&position,nullptr,nullptr)==0,"window image prefill failed");
        }
        return hits;
    }
    llama_token sample(const char *slot,bool capture) {
        // Greedy with an exact grammar: only check the 32 best logits first.
        // When none is legal, fall back to the entire vocabulary. apply()
        // does not advance the grammar, sample() does.
        const auto *logits=llama_get_logits_ith(ctx,-1);
        const int n=llama_vocab_n_tokens(vocab);
        scores.resize(n);
        for (int i=0;i<n;++i) scores[i]={i,logits[i],0};
        if(slot&&(capture||lora.rank)){
            const float *h=llama_get_embeddings_ith(ctx,-1);
            check(h,"missing action embedding");
            lora.apply(h,scores);
            llama_token_data_array all{scores.data(),size_t(n),-1,false};
            llama_sampler_apply(sampler.get(),&all);
            check(all.selected>=0&&std::isfinite(all.data[all.selected].logit),"no valid action token");
            if(capture)lora.record(slot,h,logits,all);
            auto id=all.data[all.selected].id;
            llama_sampler_accept(sampler.get(),id);
            return id;
        }
        auto top=std::min(n,32);
        std::partial_sort(scores.begin(),scores.begin()+top,scores.end(),
            [](const auto &a,const auto &b){return a.logit==b.logit?a.id<b.id:a.logit>b.logit;});
        llama_token_data_array candidates{scores.data(),size_t(top),-1,true};
        llama_sampler_apply(sampler.get(),&candidates);
        if (candidates.selected>=0) {
            const auto &best=candidates.data[candidates.selected];
            if (std::isfinite(best.logit)) {
                llama_sampler_accept(sampler.get(),best.id);
                return best.id;
            }
        }
        return llama_sampler_sample(sampler.get(),ctx,-1);
    }
public:
    Decoder(llama_context *c,const llama_vocab *v,mtmd_context *m,const char *adapter):ctx(c),vocab(v),vision(m) {
        lora.load(adapter,llama_model_n_embd_out(llama_get_model(ctx)),llama_vocab_n_tokens(vocab));
    }
    void generate() {
        auto batch=owned<llama_batch_ext_free>(llama_batch_ext_init(ctx));
        auto encode=[&](const string &s){
            std::vector<llama_token> ids(s.size()+8);
            auto n=llama_tokenize(vocab,s.data(),s.size(),ids.data(),ids.size(),false,true);
            check(n>0,"invalid thinking delimiter");
            ids.resize(n);return ids;
        };
        auto end_think=encode("</think>");
        auto cue=encode("\n\nAction:\n");
        auto thinking=owned<llama_sampler_free>(llama_sampler_chain_init(llama_sampler_chain_default_params()));
        llama_sampler_chain_add(thinking.get(),llama_sampler_init_top_k(20));
        llama_sampler_chain_add(thinking.get(),llama_sampler_init_top_p(.95f,1));
        llama_sampler_chain_add(thinking.get(),llama_sampler_init_temp(.6f));
        llama_sampler_chain_add(thinking.get(),llama_sampler_init_dist(137));
        auto advance=[&](llama_token id){
            llama_batch_ext_clear(batch.get());
            int idx=llama_batch_ext_add_token(batch.get(),0,id);
            check(idx>=0&&llama_batch_ext_set_pos(batch.get(),idx,&position)
                  &&llama_batch_ext_set_output_logits(batch.get(),idx,true),"invalid decode position");
            check(llama_process(ctx,LLAMA_PROCESS_TYPE_DECODE,batch.get())==0,"decode failed");
            ++used;
            ++position;
        };
        Injection in;
        Plan plan;
        bool can_append=false;
        while (in.receive()) {
            const bool features=in.action&&(in.action==2||lora.rank);
            llama_set_embeddings(ctx,features&&!in.think);
            auto start=clock_type::now();
            long long restore_us=0;
            const bool fresh=in.operation!=Append && in.operation!=AppendStep && in.operation!=AppendWindow;
            if (fresh) {
                if(in.operation==Begin)images.clear();
                if(in.operation==Begin||in.operation==SavePlan)plan.metadata.clear();
                // Clear sequence metadata; the saved device tensors are separate.
                llama_memory_clear(llama_get_memory(ctx),in.operation==Begin);
                position=0;
                used=0;
                if(in.operation==RestorePlan||in.operation==RestoreWindow){
                    plan.restore(ctx);
                    position=plan.position;
                    used=plan.used;
                    llama_synchronize(ctx);
                    restore_us=elapsed(start);
                }
            } else check(can_append,"cannot append to an isolated sequence");
            can_append=false;
            if (!in.grammar.empty()) {
                sampler.reset(llama_sampler_chain_init(llama_sampler_chain_default_params()));
                auto grammar=llama_sampler_init_grammar(vocab,in.grammar.c_str(),"root");
                check(grammar!=nullptr,"invalid grammar");
                llama_sampler_chain_add(sampler.get(),grammar);
                llama_sampler_chain_add(sampler.get(),llama_sampler_init_greedy());
            }
            if(in.operation!=SavePlan) {
                check(bool(sampler),"missing grammar");
                llama_sampler_reset(sampler.get());
            }
            auto chunks=owned<mtmd_input_chunks_free>(mtmd_input_chunks_init());
            std::vector<std::unique_ptr<mtmd_bitmap,decltype(&mtmd_bitmap_free)>> bitmaps;
            std::vector<mtmd_input_text> texts;
            std::vector<mtmd_input_part> input;
            texts.reserve(in.frames.size()+1); // pointers are borrowed through tokenize_from_parts
            auto text=[&](const string &s) {
                texts.push_back({s.c_str(),s.size(),false,in.operation!=Append});
                input.push_back({&texts.back(),nullptr});
            };
            for(const auto &frame:in.frames){
                if(!frame.text.empty())text(frame.text);
                if(frame.png.empty())continue;
                auto image=mtmd_helper_bitmap_init_from_buf(vision,
                    reinterpret_cast<const unsigned char *>(frame.png.data()),frame.png.size(),false,mtmd_helper_init_opt_default());
                bitmaps.emplace_back(image.bitmap,mtmd_bitmap_free);
                check(image.bitmap!=nullptr,"invalid PNG");
                input.push_back({nullptr,image.bitmap});
            }
            text(in.after);
            std::vector<const mtmd_input_part *> parts;
            for(const auto &part:input)parts.push_back(&part);
            check(mtmd_tokenize_from_parts(vision,chunks.get(),parts.data(),parts.size(),false)==0,"tokenization failed");
            // For M-RoPE, token storage and position advance are different.
            const size_t appended=mtmd_helper_get_n_tokens(chunks.get()), reused=used;
            const size_t reserve=in.think?in.think+end_think.size()+cue.size():0;
            if (used+appended+in.budget+reserve>llama_n_ctx(ctx)) {
                can_append=!fresh;
                std::cout<<"FULL "<<used<<" "<<appended<<std::endl;
                continue; // no partial prefill or command was issued
            }
            size_t hits=0;
            if(in.operation>=RestoreWindow)hits=evaluate_window(chunks.get());
            else check(mtmd_helper_eval_chunks(vision,ctx,chunks.get(),position,0,512,true,&position)==0,"prefill failed");
            used+=appended;
            llama_synchronize(ctx);
            auto prefill=elapsed(start);
            if(in.operation==SavePlan){
                plan.save(ctx,position,used);
                llama_synchronize(ctx);
                std::cout<<"SAVED "<<used<<" "<<prefill<<" "<<elapsed(start)-prefill<<std::endl;
                continue;
            }
            can_append=in.operation!=Review&&in.operation!=ReviewWindow;
            // No grammar in the thinking phase. Only counts cross the pipe.
            // Newlines and apparent actions in this phase cannot be executed.
            size_t thought=0,extra=0;
            bool closed=false;
            if(in.think){
                check(end_think.size()==1,"expected Qwen thinking token");
                llama_sampler_reset(thinking.get());
                while(thought<in.think){
                    auto id=llama_sampler_sample(thinking.get(),ctx,-1);
                    if(id==end_think[0]){closed=true;break;}
                    if(llama_vocab_is_eog(vocab,id))break;
                    advance(id);++thought;
                }
                advance(end_think[0]);
                for(size_t i=0;i<cue.size();++i){
                    if(i+1==cue.size())llama_set_embeddings(ctx,features);
                    advance(cue[i]);
                }
                extra=thought+1+cue.size();
                llama_synchronize(ctx);
                std::cout<<"THINK "<<thought<<" "<<closed<<" "<<elapsed(start)-prefill<<"\n";
            }
            string output;
            size_t generated=0;
            while (generated<in.budget) {
                const char *slot=!in.action?nullptr:generated==0?"verb":
                   (output=="click "||output=="fill ")?"target":nullptr;
                auto id=sample(slot,in.action==2);
                if (llama_vocab_is_eog(vocab,id)) break;
                char buf[1024];
                int n=llama_token_to_piece(vocab,id,buf,sizeof(buf),0,false);
                check(n>=0,"token conversion failed");
                output.append(buf,n);
                advance(id);
                ++generated;
                // A generated newline commits one command. The next packet
                // appends to this exact position, without EOS or a new turn.
                if (output.find('\n')!=string::npos) break;
            }
            const bool complete=!output.empty()&&output.find('\n')==output.size()-1;
            if (complete) output.pop_back();
            std::cout<<(complete?"CMD":"CUT")<<" "<<reused<<" "<<appended+extra<<" "<<generated
                <<" "<<used<<" "<<position<<" "<<prefill<<" "<<elapsed(start)<<" "<<restore_us<<" ";
            if(in.operation>=RestoreWindow)std::cout<<hits<<" ";
            std::cout<<(complete?output:"")<<std::endl;
        }
    }
};

int main(int argc,char **argv) try {
    check(argc==8||argc==9,"expected model projector device layers context image_tokens cpu_vision [action_lora]");
    _setmode(_fileno(stdin),_O_BINARY);
    _setmode(_fileno(stdout),_O_BINARY);
    std::ios::sync_with_stdio(false);
    llama_backend_init();
    ggml_backend_load_all();
    auto gpu=ggml_backend_dev_by_name(argv[3]);
    check(gpu!=nullptr,"GPU device unavailable");
    ggml_backend_dev_t devices[]={gpu,nullptr};
    auto model_params=llama_model_default_params();
    model_params.devices=devices;
    model_params.n_gpu_layers=string(argv[4])=="all"?999:std::stoi(argv[4]);
    auto model=owned<llama_model_free>(llama_model_load_from_file(argv[1],model_params));
    auto params=llama_context_default_params();
    params.n_ctx=std::stoi(argv[5]);
    params.n_batch=512;
    params.n_ubatch=256;
    params.n_threads=params.n_threads_batch=3;
    params.pooling_type=LLAMA_POOLING_TYPE_NONE;
    auto ctx=owned<llama_free>(llama_init_from_model(model.get(),params));
    auto mp=mtmd_context_params_default();
    mp.use_gpu=string(argv[7])!="1";
    if (mp.use_gpu) mp.device=gpu;
    mp.image_max_tokens=std::stoi(argv[6]);
    mp.n_threads=3;
    auto vision=owned<mtmd_free>(mtmd_init_from_file(argv[2],model.get(),mp));
    Decoder decoder(ctx.get(),llama_model_get_vocab(model.get()),vision.get(),argc==9?argv[8]:nullptr);
    std::cout<<"READY "<<llama_n_ctx(ctx.get())<<" plan-v3"<<std::endl;
    decoder.generate();
    vision.reset(); ctx.reset(); model.reset();
    llama_backend_free();
    return 0;
} catch(const std::exception &e) {
    std::cerr<<"direct: "<<e.what()<<std::endl;
    return 1;
}
