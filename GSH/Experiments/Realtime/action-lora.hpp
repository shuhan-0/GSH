#pragma once
#include <fstream>
#include <iomanip>
#include <sstream>
#include <limits>

// An output-projection LoRA with sparse rows, active only at the start of
// a command and of a control number. h is the model's final hidden state.
// No adjustment to free text, thinking, the grammar or the base GGUF.
struct ActionLoRA {
    int width=0,rank=0;
    std::vector<int32_t> ids;
    std::vector<float> A,B;
    void load(const char *path,int n,int vocab) {
        width=n;
        if(!path||!*path)return;
        std::ifstream f(path,std::ios::binary);
        uint32_t header[4]{};
        f.read(reinterpret_cast<char*>(header),sizeof header);
        check(f&&header[0]==0x314C5347&&header[1]==uint32_t(n)&&header[2]>0&&header[2]<=128
              &&header[3]>0&&header[3]<=uint32_t(vocab),"incompatible action LoRA");
        rank=header[2];
        ids.resize(header[3]); A.resize(size_t(width)*rank); B.resize(ids.size()*rank);
        auto read=[&](auto &v){
            f.read(reinterpret_cast<char*>(v.data()),v.size()*sizeof(v[0]));
            check(bool(f),"truncated action LoRA");
        };
        read(ids);read(A);read(B);
        for(auto id:ids)check(id>=0&&id<vocab,"invalid LoRA token");
        for(auto *v:{&A,&B})for(float x:*v)check(std::isfinite(x),"invalid LoRA weight");
        check(f.peek()==EOF,"trailing adapter data");
    }
    void apply(const float *h,std::vector<llama_token_data> &scores) const {
        if(!rank)return;
        std::vector<float> low(rank);
        for(int i=0;i<rank;i++)for(int j=0;j<width;j++)low[i]+=h[j]*A[i*width+j];
        for(size_t i=0;i<ids.size();i++){
            float delta=0;
            for(int j=0;j<rank;j++)delta+=B[i*rank+j]*low[j];
            check(std::isfinite(delta),"nonfinite action LoRA output");
            scores[ids[i]].logit+=delta;
        }
    }
    void record(const char *slot,const float *h,const float *base,
                const llama_token_data_array &candidates) const {
        std::ostringstream out;
        out<<std::setprecision(std::numeric_limits<float>::max_digits10);
        out<<"HEAD "<<slot<<" "<<candidates.data[candidates.selected].id<<" ";
        const auto *data=reinterpret_cast<const uint8_t*>(h);
        const char *digits="0123456789abcdef";
        for(size_t i=0;i<sizeof(float)*width;i++)out<<digits[data[i]>>4]<<digits[data[i]&15];
        for(size_t i=0;i<candidates.size;i++){
            const auto &v=candidates.data[i];
            if(std::isfinite(v.logit))out<<" "<<v.id<<":"<<base[v.id]<<":"<<v.logit;
        }
        std::cout<<out.str()<<"\n";
    }
};
