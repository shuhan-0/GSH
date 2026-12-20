#include <metal_stdlib>
using namespace metal;
// params[0] = seconds, block side, focus Hz, ambient Hz
// params[1] = normalized focus bounds. params[2] = first, drain, unused, unused
// Tile = last change, last copy, pending, changed + 2 * copied + 4 * in focus
bool focused(uint2 origin,uint2 dim,constant float4 *p) {
    float4 r=p[1]*float4(float2(dim),float2(dim));
    return all(float2(origin)<r.zw) && all(float2(origin)+p[0].y>r.xy);
}
kernel void compareTiles(texture2d<float,access::read> src [[texture(0)]],
                         texture2d<float,access::read> prev [[texture(1)]],
                         texture2d<float,access::read> out [[texture(2)]],
                         device float4 *tiles [[buffer(0)]], constant float4 *p [[buffer(1)]],
                         device float4 *activity [[buffer(2)]], device const uint *mask [[buffer(3)]],
                         uint2 group [[threadgroup_position_in_grid]],
                         uint2 local [[thread_position_in_threadgroup]],
                         uint lane [[thread_index_in_threadgroup]]) {
    uint n=uint(p[0].y);
    uint2 dim=uint2(prev.get_width(),prev.get_height()), origin=group*n;
    uint id=group.y*((dim.x+n-1)/n)+group.x;
    bool first=p[2].x>0, drain=p[2].y>0, hot=focused(origin,dim,p);
    float4 old=first ? float4(-50,-50,0,0) : tiles[id];
    bool due=first || (hot ? p[3].x : p[3].y)>0;
    float4 a=first?float4(0,-20,0,0):activity[id];
    threadgroup atomic_uint flags, count, amplitude;
    if (!lane) {
        atomic_store_explicit(&count,0u,memory_order_relaxed);
        atomic_store_explicit(&amplitude,0u,memory_order_relaxed);
    }
    if(!lane) atomic_store_explicit(&flags,0u,memory_order_relaxed);
    threadgroup_barrier(mem_flags::mem_threadgroup);
    uint v=0, pixels=0, peak=0;
    if (!first && !drain && mask[id]!=0) {
        for(uint y=local.y;y<n;y+=16)
            for(uint x=local.x;x<n;x+=16) {
                uint2 q=origin+uint2(x,y);
                if(all(q<dim)) {
                    float4 c=src.read(q);
                    float4 delta=abs(c-prev.read(q));
                    if(any(delta>0.0)) {
                        v|=1; pixels++;
                        // Bits 3...10 report exact pixel changes in independent subscriptions.
                        uint level=uint(round(255*max(max(delta.x,delta.y),max(delta.z,delta.w))));
                        for(uint j=0;j<uint(p[4].x);j++) {
                            uint4 r=uint4(p[5+j*2]);
                            if(level>=uint(p[6+j*2].x) && all(q>=r.xy) && all(q<r.zw)) v|=(8u<<j);
                        }
                        peak=max(peak,level);
                    }
                    if(old.z>0 && any(c!=out.read(q))) v|=2;
                }
            }
        if(pixels) {
            atomic_fetch_add_explicit(&count,pixels,memory_order_relaxed);
            atomic_fetch_max_explicit(&amplitude,peak,memory_order_relaxed);
        }
        if(v) atomic_fetch_or_explicit(&flags,v,memory_order_relaxed);
    }
    threadgroup_barrier(mem_flags::mem_threadgroup);
    if(!lane) {
        uint bits=atomic_load_explicit(&flags,memory_order_relaxed);
        bool changed=first || (bits&1u);
        bool dirty=(drain || (!first && !mask[id])) ? old.z>0 : (old.z>0 ? (bits&2u)!=0 : changed);
        // A single impulse wakes a tile. Bursts rise quickly, idle tails decay.
        uint2 extent=min(dim-origin,uint2(n));
        float coverage=float(atomic_load_explicit(&count,memory_order_relaxed))/float(extent.x*extent.y);
        float contrast=float(atomic_load_explicit(&amplitude,memory_order_relaxed))/255.0;
        float age=max(0.0f,p[0].x-a.y);
        float heat=a.x*exp(-age*3.4f);
        if(changed && !first) {
            heat=min(1.0f,heat+0.08f+0.23f*sqrt(coverage)+0.08f*contrast);
            a.xy=float2(heat,p[0].x);
        }
        float hz=hot?p[0].z:p[0].w;
        if(p[3].z>0 && !hot) {
            float demand=heat>.87 ? 60 : heat>.58 ? 30 : heat>.35 ? 15 : heat>.16 ? 8 : 2;
            hz=min(p[0].w, demand);
            hz=max(1.0f,floor(hz));
            due=first || (floor((p[0].x+.000001f)*hz)>floor((old.y+.000001f)*hz));
        }
        a.z=hz;
        activity[id]=a;
        bool publish=dirty && due;
        tiles[id]=float4(changed?p[0].x:old.x, publish?p[0].x:old.y,
                         dirty && !publish ? 1:0,(changed?1:0)+(publish?2:0)+(hot?4:0)+float(bits&0x7f8u));
    }
}
// Separate dispatch: each output pixel has exactly one owner.
kernel void copyTiles(texture2d<float,access::read> src [[texture(0)]],
                       texture2d<float,access::write> prev [[texture(1)]],
                       texture2d<float,access::write> out [[texture(2)]],
                       device const float4 *tiles [[buffer(0)]], constant float4 *p [[buffer(1)]],
                       uint2 g [[threadgroup_position_in_grid]], uint2 local [[thread_position_in_threadgroup]]) {
    uint n=uint(p[0].y), w=out.get_width(),h=out.get_height();
    uint flags=uint(tiles[g.y*((w+n-1)/n)+g.x].w)&3u;
    if(!flags) return;
    for(uint y=local.y;y<n;y+=16)
        for(uint x=local.x;x<n;x+=16) {
            uint2 q=g*n+uint2(x,y);
            if(q.x<w && q.y<h) {
                float4 v=src.read(q);
                if(flags&1u) prev.write(v,q);
                if(flags&2u) out.write(v,q);
            }
        }
}
kernel void drainTiles(texture2d<float,access::read> prev [[texture(0)]],
                       texture2d<float,access::write> out [[texture(1)]],
                       device const float4 *tiles [[buffer(0)]], constant float4 *p [[buffer(1)]],
                       uint2 g [[threadgroup_position_in_grid]], uint2 local [[thread_position_in_threadgroup]]) {
    uint n=uint(p[0].y), w=out.get_width(),h=out.get_height();
    if(!(uint(tiles[g.y*((w+n-1)/n)+g.x].w)&2u)) return;
    for(uint y=local.y;y<n;y+=16)
        for(uint x=local.x;x<n;x+=16) {
            uint2 q=g*n+uint2(x,y);
            if(q.x<w && q.y<h) out.write(prev.read(q),q);
        }
}
struct Vert { float4 pos [[position]]; float2 uv; };
vertex Vert fullScreen(uint id [[vertex_id]]) {
    float2 v=float2((id<<1)&2,id&2);
    return {float4(v*float2(2,-2)+float2(-1,1),0,1),v};
}
fragment float4 preview(Vert in [[stage_in]], texture2d<float> img [[texture(0)]]) {
    constexpr sampler s(coord::normalized, address::clamp_to_edge, filter::linear);
    return float4(img.sample(s,in.uv).rgb,1);
}
