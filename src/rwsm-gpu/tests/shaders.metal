// Shaders for the tests of rwsm-gpu. macOS compiles them (`macbench shaders`) and the engine stores what arrives, see tests/shaders/README.md.
// Every kernel writes into buffer 0 and reads the same numbers from buffer 1; tests/run.rs has the right results.
#include <metal_stdlib>
using namespace metal;

kernel void work(device float4* data [[buffer(0)]], uint i [[thread_position_in_grid]]) {
    float4 v = data[i];
    for (int n = 0; n < 256; n++) v = fma(v, float4(0.999f), float4(0.001f, 0.002f, 0.003f, 0.004f));
    data[i] = v;
}

kernel void integers(device uint* out [[buffer(0)]], const device uint* in [[buffer(1)]], uint i [[thread_position_in_grid]]) {
    uint a = in[i], b = in[i + 1];
    int c = int(a), d = int(b);
    device uint* o = out + i * 32;
    o[0] = a + b; o[1] = a * b; o[2] = a / (b | 1); o[3] = a % (b | 1);
    o[4] = uint(c / (d | 1)); o[5] = uint(c % (d | 1)); o[6] = a << (b & 31); o[7] = uint(c >> (b & 31));
    o[8] = clz(a >> (b & 31)); o[9] = ctz(a << (b & 31)); o[10] = popcount(a); o[11] = reverse_bits(a);
    o[12] = rotate(a, b); o[13] = mulhi(a, b); o[14] = uint(mulhi(c, d)); o[15] = extract_bits(a, b & 15, 9);
    o[16] = uint(extract_bits(c, b & 15, 9)); o[17] = insert_bits(a, b, 5, 11); o[18] = absdiff(a, b); o[19] = uint(abs(c));
    o[20] = min(a, b); o[21] = uint(max(c, d)); o[22] = uint(clamp(c, -1000, 1000)); o[23] = addsat(a, b);
    o[24] = uint(subsat(c, d)); o[25] = hadd(a, b); o[26] = uint(rhadd(c, d)); o[27] = select(a, b, c < d);
    o[28] = uint(as_type<short2>(a).x) ^ uint(uchar(b)); o[29] = uint(char(a)); o[30] = a > b ? uint(ushort(a)) : ~b; o[31] = uint(mad24(c & 0xfffff, 13, d));
}

kernel void longs(device uint2* out [[buffer(0)]], const device uint* in [[buffer(1)]], uint i [[thread_position_in_grid]]) {
    ulong a = as_type<ulong>(uint2(in[i], in[i + 1])), b = as_type<ulong>(uint2(in[i + 2], in[i + 3]));
    ulong o[8] = { a + b, a * b, a / (b >> 40 | 1), a >> (b & 63), ulong(long(a) >> 7), a < b, a < b ? a : b, ulong(long(int(a))) };
    for (uint k = 0; k < 8; k++) out[i * 8 + k] = as_type<uint2>(o[k]);
}

kernel void floats(device float* out [[buffer(0)]], const device uint* in [[buffer(1)]], uint i [[thread_position_in_grid]]) {
    float a = float(in[i] >> 8) / 16777216.0f, b = float(in[i + 1] >> 8) / 1048576.0f - 8.0f;
    device float* o = out + i * 48;
    o[0] = sin(b); o[1] = cos(b); o[2] = tan(a); o[3] = asin(a); o[4] = acos(a); o[5] = atan(b); o[6] = atan2(a, b); o[7] = exp(b);
    o[8] = exp2(b); o[9] = log(a + 0.1f); o[10] = log2(a + 0.1f); o[11] = log10(a + 0.1f); o[12] = pow(a, 2.5f); o[13] = powr(a + 0.1f, b); o[14] = sqrt(a); o[15] = rsqrt(a + 0.1f);
    o[16] = floor(b); o[17] = ceil(b); o[18] = round(b); o[19] = rint(b); o[20] = trunc(b); o[21] = fract(b); o[22] = fabs(b); o[23] = fmod(b, 1.7f);
    o[24] = saturate(b); o[25] = mix(a, b, 0.3f); o[26] = step(a, b); o[27] = smoothstep(-2.0f, 3.0f, b); o[28] = sign(b); o[29] = fma(a, b, 1.5f); o[30] = copysign(a, b); o[31] = fmin(a, b);
    o[32] = fmax3(a, b, 0.5f); o[33] = median3(a, b, 0.5f); o[34] = clamp(b, -1.0f, 1.0f); o[35] = sinh(a); o[36] = cosh(a); o[37] = tanh(b); o[38] = sinpi(a); o[39] = cospi(a);
    int e; o[40] = frexp(b, e); o[41] = float(e); o[42] = ldexp(a, 3); float w; o[43] = modf(b, w); o[44] = w; float c; o[45] = sincos(b, c); o[46] = c; o[47] = fdim(b, a);
}

kernel void vectors(device float4* out [[buffer(0)]], const device float4* in [[buffer(1)]], uint i [[thread_position_in_grid]]) {
    float4 a = float4(as_type<uint4>(in[i]) & 0xffff) / 65536.0f, b = float4(as_type<uint4>(in[i + 1]) >> 16) / 65536.0f;
    float4x4 m = float4x4(a, b, a.wzyx, b.yxwz);
    float3x3 r = float3x3(a.xyz, b.xyz, a.zxy);
    device float4* o = out + i * 8;
    o[0] = m * a; o[1] = b * m; o[2] = transpose(m)[1]; o[3] = float4(dot(a, b), length(a), distance(a, b), determinant(r));
    o[4] = float4(cross(a.xyz, b.xyz), any(a > b)); o[5] = normalize(a); o[6] = float4(reflect(a.xyz, normalize(b.xyz)), all(a > 0.001f)); o[7] = select(a, b, isnan(a) || a < b);
}

kernel void small(device uint* out [[buffer(0)]], const device uint* in [[buffer(1)]], const device half4* halves [[buffer(2)]], uint i [[thread_position_in_grid]]) {
    device uint* o = out + i * 16;
    uchar4 a = ((const device uchar4*)in)[i]; short2 s = as_type<short2>(in[i + 1]); half4 h = halves[i];
    o[0] = as_type<uint>(uchar4(a.wzyx + uchar4(1, 2, 3, 200))); o[1] = as_type<uint>(short2(s * short2(7, -3))); o[2] = uint(ushort(s.x) / ushort(7)); o[3] = as_type<uint>(half2(h.xy * h.zw));
    o[4] = as_type<uint>(half2(max(h.x, h.y), sqrt(abs(h.z)))); o[5] = as_type<uint>(float(h.w)); o[6] = pack_float_to_unorm4x8(float4(a) / 255.0f); o[7] = pack_float_to_snorm2x16(float2(h.xy) / 4.0f);
    o[8] = as_type<uint>(unpack_unorm4x8_to_float(in[i]).y); o[9] = as_type<uint>(unpack_snorm2x16_to_float(in[i]).y); o[10] = pack_half_to_unorm4x8(h / 4.0h); o[11] = as_type<uint>(half2(half(a.x), half(s.y)));
    o[12] = uint(ushort(h.x * 10.0h)); o[13] = uint(int(char4(a).x)); o[14] = pack_float_to_srgb_unorm4x8(float4(a) / 255.0f); o[15] = pack_float_to_unorm10a2(float4(a) / 255.0f);
}

struct Inner { packed_float3 p; uchar kind; short2 s; };
struct Outer { float3 a; Inner in[3]; float2x3 m; uint last; };
kernel void structs(device Outer* out [[buffer(0)]], const device uint* in [[buffer(1)]], constant Outer& from [[buffer(3)]], uint i [[thread_position_in_grid]]) {
    Outer o = from;
    o.a = float3(in[i] & 255, i, 3);
    o.in[i % 3].p += 1.0f; o.in[(i + 1) % 3].kind = uchar(i); o.in[2].s.y = short(i) - 5;
    o.m[1] = o.m * float2(1, 2);
    o.last = i * from.last;
    out[i] = o;
}

constant float table[8] = { 3, 1, 4, 1, 5, 9, 2, 6 };
constant uint3 colors[4] = { { 1, 2, 3 }, { 40, 50, 60 }, { 700, 800, 900 }, { 1, 1, 2 } };
kernel void arrays(device uint* out [[buffer(0)]], const device uint* in [[buffer(1)]], uint i [[thread_position_in_grid]]) {
    uint a[16]; float2 f[4];
    for (uint k = 0; k < 16; k++) a[k] = in[i + k] & 1023;
    for (uint k = 0; k < 15; k++) for (uint j = 0; j < 15 - k; j++) if (a[j] > a[j + 1]) { uint t = a[j]; a[j] = a[j + 1]; a[j + 1] = t; }
    for (uint k = 0; k < 4; k++) f[k] = float2(table[(in[i] + k) & 7], k);
    f[in[i + 1] & 3].y = 10;
    device uint* o = out + i * 8;
    o[0] = a[0]; o[1] = a[7]; o[2] = a[15]; o[3] = a[in[i] & 15]; o[4] = uint(f[0].x + f[1].x * 10 + f[2].x * 100 + f[3].x * 1000); o[5] = uint(f[0].y + f[1].y * 10 + f[2].y * 100 + f[3].y * 1000);
    o[6] = colors[in[i] & 3].y; o[7] = colors[in[i] & 3][in[i + 1] % 3];
}

kernel void branches(device uint* out [[buffer(0)]], const device uint* in [[buffer(1)]], uint i [[thread_position_in_grid]]) {
    uint a = in[i], n = 0, r = 0;
    while (true) {
        n++;
        if ((a & 7) == 3) { r += 100; a = a * 5 + 1; if (n > 6) break; continue; }
        if (a & 1) { r ^= a; if (in[a & 63] > 0x80000000) { r += 7; for (uint k = 0; k < (a & 15); k++) { if (in[k + n] & 16) { r += k; if (in[k] & 32) { r *= 3; break; } } else if (k == 9) { out[i * 4] = r; out[i * 4 + 1] = 77; return; } r++; } } }
        switch (a & 15) { case 0: r += 1; case 4: r += 2; break; case 2: r += 4; if (n == 3) break; r += 8; break; case 8: a += 3; continue; case 14: case 12: r = r * 2 + 1; break; default: r ^= 0x55; }
        a = a >> 1 ^ (a & 1 ? 0xedb88320 : 0);
        if (n > 20 || (r & 0xff) == 0x42) break;
    }
    do { r += a & 3; a >>= 2; } while (a != 0 && r % 11 != 5);
    if ((r & 1 && a > 2) || (n == 21 && !(r & 6))) r += 1000; else r += 1;
    out[i * 4] = r; out[i * 4 + 1] = n; out[i * 4 + 2] = a;
}

kernel void group(device uint* out [[buffer(0)]], const device uint* in [[buffer(1)]], threadgroup uint* room [[threadgroup(0)]], device atomic_uint* sums [[buffer(4)]], uint g [[threadgroup_position_in_grid]], uint l [[thread_index_in_threadgroup]], uint i [[thread_position_in_grid]], uint size [[threads_per_threadgroup]]) {
    threadgroup atomic_int total; threadgroup float3 shared[4]; threadgroup uchar small[16];
    if (l == 0) atomic_store_explicit(&total, 5, memory_order_relaxed);
    room[l] = in[i]; small[l & 15] = uchar(l * 3);
    if (l < 4) shared[l] = float3(l, g, 2);
    threadgroup_barrier(mem_flags::mem_threadgroup);
    uint next = room[(l + 1) % size];
    atomic_fetch_add_explicit(&total, int(next & 255), memory_order_relaxed);
    atomic_fetch_add_explicit(&sums[0], in[i] & 0xffff, memory_order_relaxed); atomic_fetch_max_explicit(&sums[1], in[i], memory_order_relaxed);
    atomic_fetch_xor_explicit(&sums[2], in[i], memory_order_relaxed); atomic_fetch_or_explicit(&sums[3], in[i] & 0xf0f, memory_order_relaxed);
    uint seen = 0; while (!atomic_compare_exchange_weak_explicit(&sums[4], &seen, seen + 3, memory_order_relaxed, memory_order_relaxed)) {}
    threadgroup_barrier(mem_flags::mem_threadgroup | mem_flags::mem_device);
    out[i * 4] = next; out[i * 4 + 1] = uint(atomic_load_explicit(&total, memory_order_relaxed)); out[i * 4 + 2] = uint(shared[l & 3].x * 100 + shared[l & 3].y * 10 + shared[l & 3].z); out[i * 4 + 3] = small[(l + 5) & 15];
}

kernel void pointers(device uint* out [[buffer(0)]], const device uint* in [[buffer(1)]], const device uint* other [[buffer(2)]], uint i [[thread_position_in_grid]]) {
    const device uint* p = in[i] & 1 ? in + 3 : other;
    uint r = 0;
    for (const device uint* e = p + (in[i] >> 1 & 7); p != e; p++) r = r * 31 + *p;
    uint a[3] = { i, 2, 3 }, b[3] = { 4, 5, i };
    thread uint* q = in[i] & 2 ? a : b;
    q[in[i + 1] % 3] += 10;
    out[i * 2] = r; out[i * 2 + 1] = a[0] + a[1] * 100 + a[2] * 10000 + b[0] * 3 + b[1] * 7 + b[2] * 11;
}

__attribute__((noinline)) float2 turned(float2 v, thread float& len, uint n) { len = length(v); if (n & 1) return float2(-v.y, v.x); for (uint k = 0; k < n; k++) v = v * 0.5f + 1.0f; return v; }
kernel void calls(device float4* out [[buffer(0)]], const device uint* in [[buffer(1)]], uint i [[thread_position_in_grid]]) {
    float l, l2; float2 a = turned(float2(in[i] & 15, 3), l, i), b = turned(a, l2, in[i] & 3);
    out[i] = float4(b, l, l2);
}

constant int number [[function_constant(5)]];
constant bool flag [[function_constant(6)]];
constant float scale = flag ? 2.0f : 3.0f;
kernel void constants(device float* out [[buffer(0)]], const device uint* in [[buffer(1)]], device uint* never [[buffer(7), function_constant(flag)]], uint i [[thread_position_in_grid]]) { out[i] = number * scale + (in[i] & 7); }

kernel void positions(device uint* out [[buffer(0)]], uint3 p [[thread_position_in_grid]], uint3 l [[thread_position_in_threadgroup]], uint3 g [[threadgroup_position_in_grid]], uint3 size [[threads_per_grid]], uint3 each [[threads_per_threadgroup]], uint3 groups [[threadgroups_per_grid]], uint x [[thread_index_in_threadgroup]]) {
    device uint* o = out + (p.x + p.y * size.x + p.z * size.x * size.y) * 4;
    o[0] = p.x | p.y << 8 | p.z << 16 | x << 24; o[1] = l.x | l.y << 8 | l.z << 16; o[2] = g.x | g.y << 8 | g.z << 16; o[3] = each.x | each.y << 8 | groups.x << 16 | groups.y << 24;
}

kernel void textures(device float4* out [[buffer(0)]], texture2d<float> t [[texture(0)]], texture2d<float, access::write> w [[texture(1)]], texture2d_array<uint> layers [[texture(2)]], texture3d<half> solid [[texture(3)]], depth2d<float> depth [[texture(4)]], texturecube<float> cube [[texture(5)]], sampler s [[sampler(0)]], uint i [[thread_position_in_grid]]) {
    constexpr sampler near(filter::nearest, address::repeat), pixels(coord::pixel, filter::linear), compare(compare_func::less, filter::nearest);
    float2 at = (float2(i % 4, i / 4) + 0.5f) / 4.0f;
    device float4* o = out + i * 12;
    o[0] = t.sample(s, at); o[1] = t.sample(near, at + 1.0f); o[2] = t.read(uint2(i % 4, i / 4)); o[3] = t.sample(pixels, float2(i % 4, i / 4) + 0.5f);
    o[4] = t.sample(s, at, level(1)); o[5] = float4(layers.read(uint2(i % 4, i / 4), 1)); o[6] = float4(solid.sample(s, float3(at, 0.75f))); o[7] = t.gather(near, at, int2(0), component::y);
    o[8] = float4(depth.sample_compare(compare, at, 0.5f), depth.sample(near, at), depth.read(uint2(i % 4, 0)), 0); o[9] = cube.sample(near, float3(i % 3 == 0, i % 3 == 1, i % 3 == 2) * (i % 2 ? 1.0f : -1.0f));
    o[10] = float4(t.get_width(), t.get_height(1), t.get_num_mip_levels(), layers.get_array_size()); o[11] = float4(solid.get_depth(), cube.get_width(), 0, 0);
    w.write(float4(at, 0.25f, 1), uint2(i % 4, i / 4));
}

struct Things { texture2d<float> t [[id(0)]]; sampler s [[id(1)]]; device float4* data [[id(2)]]; float number [[id(3)]]; };
kernel void arguments(device float4* out [[buffer(0)]], constant Things& a [[buffer(3)]], uint i [[thread_position_in_grid]]) { out[i] = a.t.sample(a.s, float2(i & 3, i >> 2) / 4.0f, level(0)) + a.data[i] * a.number; }

kernel void shared_groups(device uint* out [[buffer(0)]], const device uint* in [[buffer(1)]], uint i [[thread_position_in_grid]], uint n [[simdgroup_index_in_threadgroup]], uint l [[thread_index_in_simdgroup]], uint size [[threads_per_simdgroup]]) { out[i * 2] = l < size; out[i * 2 + 1] = n * size + l; }

struct V { float4 at [[position]]; float2 uv; float4 color; };
vertex V vs(uint v [[vertex_id]], uint i [[instance_id]]) {
    float2 c = float2(v & 1, v >> 1), o = float2(i % 100, i / 100) / 50.0f - 1.0f;
    V r; r.at = float4(o + c * 0.1f, float(i) / 10000.0f, 1); r.uv = c; r.color = float4(fract(i * 0.37f), fract(i * 0.71f), 0.5f, 0.5f); return r;
}
fragment float4 fs(V in [[stage_in]], texture2d<float> t [[texture(0)]]) { constexpr sampler s(filter::linear); return in.color * t.sample(s, in.uv); }

struct Point { float4 at [[attribute(0)]]; float2 uv [[attribute(3)]]; uint4 n [[attribute(1)]]; };
struct Between { float4 at [[position, invariant]]; float2 uv [[user(texture_place)]]; uint id [[flat]]; half4 tint [[center_no_perspective]]; float3 one; float3 two; float clip [[clip_distance]] [1]; };
vertex Between placed(Point p [[stage_in]], constant float4x4& m [[buffer(1)]], uint v [[vertex_id]]) {
    Between r; r.at = m * p.at; r.uv = p.uv; r.id = p.n.y + v / 3; r.tint = half4(p.at.x * 0.5h + 0.5h, 0.25h, 0, 1); r.one = float3(p.uv, 1); r.two = float3(p.n.xyz); r.clip[0] = p.at.x + 0.75f; return r;
}
struct Between2 { float4 at [[position]]; half4 tint [[center_no_perspective]]; uint id [[flat]]; float2 uv [[user(texture_place)]]; float3 one; float3 two; };
struct Targets { float4 a [[color(0)]]; uint4 b [[color(1)]]; float depth [[depth(any)]]; };
fragment Targets split(Between2 in [[stage_in]], bool front [[front_facing]]) {
    if (in.uv.x > 0.5f && in.uv.y > 0.5f) discard_fragment();
    Targets r; r.a = float4(in.at.xy, float(in.tint.x), in.uv.x); r.b = uint4(in.id, front, uint(in.two.z), uint(abs(dfdx(in.at.x)) * 10.0f + fwidth(in.at.y))); r.depth = in.uv.x; return r;
}
fragment void only_depth(Between2 in [[stage_in]], device atomic_uint* n [[buffer(0)]]) { if (in.uv.x < 0.5f) atomic_fetch_add_explicit(n, 1, memory_order_relaxed); }

// Every kind of fixed sampler. The level says which one it is.
kernel void samplers(device float4* out [[buffer(0)]], texture2d<float> t [[texture(0)]], uint i [[thread_position_in_grid]]) {
    float2 at = float2(i); float4 r = 0;
    { constexpr sampler x(filter::linear); r += t.sample(x, at, level(1)); }
    { constexpr sampler x(filter::nearest); r += t.sample(x, at, level(2)); }
    { constexpr sampler x(mag_filter::linear); r += t.sample(x, at, level(3)); }
    { constexpr sampler x(min_filter::linear); r += t.sample(x, at, level(4)); }
    { constexpr sampler x(mip_filter::nearest); r += t.sample(x, at, level(5)); }
    { constexpr sampler x(mip_filter::linear); r += t.sample(x, at, level(6)); }
    { constexpr sampler x(s_address::repeat); r += t.sample(x, at, level(7)); }
    { constexpr sampler x(t_address::repeat); r += t.sample(x, at, level(8)); }
    { constexpr sampler x(r_address::repeat); r += t.sample(x, at, level(9)); }
    { constexpr sampler x(address::clamp_to_zero); r += t.sample(x, at, level(10)); }
    { constexpr sampler x(address::mirrored_repeat); r += t.sample(x, at, level(11)); }
    { constexpr sampler x(address::clamp_to_border); r += t.sample(x, at, level(12)); }
    { constexpr sampler x(address::clamp_to_border, border_color::opaque_white); r += t.sample(x, at, level(13)); }
    { constexpr sampler x(address::clamp_to_border, border_color::opaque_black); r += t.sample(x, at, level(14)); }
    out[i] = r;
}
kernel void more_samplers(device float4* out [[buffer(0)]], texture2d<float> t [[texture(0)]], uint i [[thread_position_in_grid]]) {
    float2 at = float2(i); float4 r = 0;
    { constexpr sampler x(coord::pixel); r += t.sample(x, at, level(15)); }
    { constexpr sampler x(compare_func::less); r += t.sample(x, at, level(16)); }
    { constexpr sampler x(compare_func::less_equal); r += t.sample(x, at, level(17)); }
    { constexpr sampler x(compare_func::greater); r += t.sample(x, at, level(18)); }
    { constexpr sampler x(compare_func::greater_equal); r += t.sample(x, at, level(19)); }
    { constexpr sampler x(compare_func::equal); r += t.sample(x, at, level(20)); }
    { constexpr sampler x(compare_func::not_equal); r += t.sample(x, at, level(21)); }
    { constexpr sampler x(compare_func::always); r += t.sample(x, at, level(22)); }
    { constexpr sampler x(compare_func::never); r += t.sample(x, at, level(23)); }
    { constexpr sampler x(max_anisotropy(2)); r += t.sample(x, at, level(24)); }
    { constexpr sampler x(max_anisotropy(4)); r += t.sample(x, at, level(25)); }
    { constexpr sampler x(max_anisotropy(16)); r += t.sample(x, at, level(26)); }
    { constexpr sampler x(lod_clamp(1.0f, 3.0f)); r += t.sample(x, at, level(27)); }
    { constexpr sampler x(lod_clamp(0.0f, 0.5f)); r += t.sample(x, at, level(28)); }
    out[i] = r;
}

kernel void more_textures(device float4* out [[buffer(0)]], texture2d<float> t [[texture(0)]], texture2d<float, access::read_write> both [[texture(1)]], texture2d_ms<float> ms [[texture(2)]], texture1d<float> line [[texture(3)]], texture2d_array<float, access::write> layers [[texture(4)]], texture3d<float, access::write> solid [[texture(5)]], texturecube_array<float> cubes [[texture(6)]], depthcube<float> shadow [[texture(7)]], depth2d_array<float> shadows [[texture(8)]], texture2d_array<half> halves [[texture(9)]], texture_buffer<float> flat [[texture(10)]], texture2d<int, access::write> whole [[texture(11)]], depth2d_ms<float> deep [[texture(12)]], sampler s [[sampler(0)]], uint i [[thread_position_in_grid]]) {
    device float4* o = out + i * 20; float2 at = float2(i % 4, i / 4) / 4.0f; uint2 p = uint2(i % 4, i / 4);
    o[0] = t.sample(s, at, gradient2d(float2(0.5f, 0), float2(0, 0.5f))); o[1] = t.sample(s, at, bias(0.5f)); o[2] = t.sample(s, at, level(0), int2(1, -1)); o[3] = t.sample(s, at, min_lod_clamp(1.0f));
    o[4] = both.read(p); both.write(o[4] + 1.0f, p); both.fence(); o[5] = both.read(p); o[6] = ms.read(p, i % 4); o[7] = line.sample(s, at.x); o[8] = line.read(i);
    layers.write(o[4], p, i % 2); solid.write(o[4], uint3(p, i % 2)); whole.write(int4(i, -1, 2, 3), p);
    o[9] = cubes.sample(s, float3(at, 1), i % 2); o[10] = shadow.sample_compare(s, float3(at, 1), 0.5f); o[11] = shadows.sample_compare(s, at, i % 2, 0.5f, level(0)); o[12] = float4(halves.sample(s, at, i % 2)); o[13] = flat.read(i);
    o[14] = t.gather(s, at, int2(1, 0)); o[15] = shadows.gather_compare(s, at, i % 2, 0.5f); o[16] = float4(deep.read(p, 1), ms.get_num_samples(), layers.get_array_size(), solid.get_height()); o[17] = t.read(p >> 1, 1);
}

kernel void groups_of_threads(device uint* out [[buffer(0)]], const device uint* in [[buffer(1)]], uint i [[thread_position_in_grid]], uint l [[thread_index_in_simdgroup]]) {
    device uint* o = out + i * 12;
    o[0] = simd_sum(in[i]); o[1] = simd_max(in[i]); o[2] = simd_is_first(); o[3] = simd_broadcast_first(i); o[4] = simd_prefix_exclusive_sum(1u); o[5] = simd_any(l == 3); o[6] = simd_all(l < 100); o[7] = simd_shuffle(i, 0); o[8] = uint(ulong(simd_active_threads_mask())); o[9] = simd_min(int(in[i])); o[10] = simd_or(in[i]); o[11] = as_type<uint>(simd_sum(float(l)));
    simdgroup_barrier(mem_flags::mem_device);
}

struct Bright { float4 color [[color(0)]]; uint mask [[sample_mask]]; };
fragment Bright samples(float4 at [[position]], uint n [[sample_id]], uint mask [[sample_mask]], float2 p [[point_coord]], uint prim [[primitive_id]]) { Bright r; r.color = float4(n, p, float(prim)); r.mask = mask & ~1u; return r; }
struct Dot { float4 at [[position]]; float size [[point_size]]; uint layer [[render_target_array_index]]; uint view [[viewport_array_index]]; };
vertex Dot dots(uint v [[vertex_id]], uint base [[base_vertex]], uint first [[base_instance]]) { Dot d; d.at = float4(v, base, first, 1); d.size = 3; d.layer = v; d.view = v / 2; return d; }
