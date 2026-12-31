// Downsample the selected WGC region on device. The SRV maps BGRA to logical RGB.
Texture2D<float4> source : register(t0);
RWStructuredBuffer<uint> outputPixels : register(u0);
cbuffer VideoParams : register(b0) {
    uint4 dimensions;
    uint4 crop;
};

[numthreads(16,16,1)]
void preview(uint3 pos : SV_DispatchThreadID) {
    if (any(pos.xy >= dimensions.xy)) return;
    uint2 lo = pos.xy * crop.zw / dimensions.xy;
    uint2 hi = (pos.xy + 1) * crop.zw / dimensions.xy;
    float3 sum = 0;
    for (uint y = lo.y; y < hi.y; ++y)
        for (uint x = lo.x; x < hi.x; ++x)
            sum += source[crop.xy + uint2(x,y)].rgb;
    uint3 rgb = (uint3)round(saturate(sum / ((hi.x-lo.x) * (hi.y-lo.y))) * 255.0);
    outputPixels[pos.y * dimensions.x + pos.x] = rgb.r | (rgb.g << 8) | (rgb.b << 16);
}
