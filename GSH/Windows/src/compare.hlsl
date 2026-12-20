// The CPU only needs the exact bounding rectangle and eight subscription bits.
// Reduce in group memory before contending on the five shared output words.
Texture2D<float4> current : register(t0);
Texture2D<float4> previous : register(t1);
RWStructuredBuffer<uint> result : register(u0);
cbuffer Watch : register(b0) {
    uint4 meta;  // width, height, number of regions
    uint4 bounds[8];
    uint4 thresholds[2];
};
groupshared uint left, top, right, bottom, hits;

[numthreads(16,16,1)]
void compare(uint3 pos : SV_DispatchThreadID, uint lane : SV_GroupIndex) {
    if (lane == 0) left = top = right = bottom = hits = 0;
    GroupMemoryBarrierWithGroupSync();
    uint2 p = pos.xy;
    if (all(p < meta.xy)) {
        float4 d = abs(current[p] - previous[p]);
        uint delta = (uint)round(255 * max(max(d.x,d.y),max(d.z,d.w)));
        if (delta > 0) {
            InterlockedMax(left, meta.x-p.x);
            InterlockedMax(top, meta.y-p.y);
            InterlockedMax(right, p.x+1);
            InterlockedMax(bottom, p.y+1);
            uint bits = 0;
            for (uint i = 0; i < meta.z; ++i) {
                if (delta >= thresholds[i/4][i%4] && all(p >= bounds[i].xy) && all(p < bounds[i].zw))
                    bits |= 1u << i;
            }
            if (bits) InterlockedOr(hits, bits);
        }
    }
    GroupMemoryBarrierWithGroupSync();
    if (lane == 0 && right > 0) {
        InterlockedMax(result[0],left);
        InterlockedMax(result[1],top);
        InterlockedMax(result[2],right);
        InterlockedMax(result[3],bottom);
        InterlockedOr(result[4],hits);
    }
}
