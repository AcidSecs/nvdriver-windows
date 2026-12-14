// d3d12_probe: small D3D12 checks for bring-up on a new GPU, no shaders files or SDK layers needed.
//   1 copy:    upload -> default -> readback (16 MiB) on the COPY queue
//   2 direct:  the same on the DIRECT queue (graphics engine)
//   3 uav:     ClearUnorderedAccessViewUint on a 16 MiB buffer, COMPUTE queue
//   4 rtv:     ClearRenderTargetView on a 512x512 RGBA8 texture, DIRECT queue, read back by CopyTextureRegion
//   5 cs:      compute shader (HLSL compiled at run time by d3dcompiler_47, cs_5_0) writes i*3+7, DIRECT queue
//   6 cs-c:    the same shader on the COMPUTE queue
//   7 bench:   copy queue / direct queue VRAM copy bandwidth (best of 5, 256 MiB) and dispatch round trip
//   "d3d11":   D3D11 at the highest feature level: rtv clear, compute shader, VRAM copy bandwidth
//   "tdr":     hang the GPU with a looping compute shader and report the device removal (TDR test)
//   "oversub": D3D11 buffers past the VRAM size, each filled and checked (VidMm eviction and restore)
//   "slow": sleep 200 ms after every fence wait (tells work that finishes late from work that never runs)
// Every wait has a 5 s timeout; a timeout is reported as HANG and the rest is skipped.
// Build (x64 Native Tools): cl /O2 /EHsc /std:c++17 d3d12_probe.cpp d3d12.lib d3d11.lib dxgi.lib d3dcompiler.lib gdi32.lib
#include <windows.h>
#include <d3d12.h>
#include <dxgi1_6.h>
#include <d3dcompiler.h>
#include <d3d11.h>
#include <psapi.h>
#include <winternl.h>
#include <d3dkmthk.h>
#include <cstdio>
#include <cstdint>
#include <cstring>
#include <vector>
#include <chrono>

#define CHK(x)                                                                         \
    do {                                                                               \
        HRESULT hr_ = (x);                                                             \
        if (FAILED(hr_)) {                                                             \
            printf("FAIL %s = 0x%08lx (line %d)\n", #x, (unsigned long)hr_, __LINE__); \
            if (g_dev) printf("device removed reason 0x%08lx\n", (unsigned long)g_dev->GetDeviceRemovedReason()); \
            fflush(stdout);                                                            \
            ExitProcess(2);                                                            \
        }                                                                              \
    } while (0)

static ID3D12Device* g_dev = nullptr;
static int g_fail = 0;
static bool g_slow = false;  // "slow": sleep 200 ms after each fence wait (finds early completion)

struct Q {
    ID3D12CommandQueue* q = nullptr;
    ID3D12CommandAllocator* a = nullptr;
    ID3D12GraphicsCommandList* l = nullptr;
    ID3D12Fence* f = nullptr;
    UINT64 v = 0;
    HANDLE e = nullptr;
    D3D12_COMMAND_LIST_TYPE t;
    const char* name;
};

static Q make_q(D3D12_COMMAND_LIST_TYPE t, const char* name) {
    Q q;
    q.t = t;
    q.name = name;
    D3D12_COMMAND_QUEUE_DESC d = {};
    d.Type = t;
    CHK(g_dev->CreateCommandQueue(&d, IID_PPV_ARGS(&q.q)));
    CHK(g_dev->CreateCommandAllocator(t, IID_PPV_ARGS(&q.a)));
    CHK(g_dev->CreateCommandList(0, t, q.a, nullptr, IID_PPV_ARGS(&q.l)));
    CHK(q.l->Close());
    CHK(g_dev->CreateFence(0, D3D12_FENCE_FLAG_NONE, IID_PPV_ARGS(&q.f)));
    q.e = CreateEventW(nullptr, FALSE, FALSE, nullptr);
    return q;
}

static void begin(Q& q, ID3D12PipelineState* pso = nullptr) {
    CHK(q.a->Reset());
    CHK(q.l->Reset(q.a, pso));
}

// Close, execute, wait. Returns GPU+CPU wall time in ms, or -1 on a timeout (HANG).
static double run(Q& q, DWORD timeout_ms = 5000) {
    CHK(q.l->Close());
    ID3D12CommandList* ls[] = {q.l};
    auto t0 = std::chrono::high_resolution_clock::now();
    q.q->ExecuteCommandLists(1, ls);
    CHK(q.q->Signal(q.f, ++q.v));
    if (q.f->GetCompletedValue() < q.v) {
        CHK(q.f->SetEventOnCompletion(q.v, q.e));
        if (WaitForSingleObject(q.e, timeout_ms) != WAIT_OBJECT_0) {
            printf("HANG on %s queue: fence %llu completed %llu, removed reason 0x%08lx\n", q.name,
                   (unsigned long long)q.v, (unsigned long long)q.f->GetCompletedValue(),
                   (unsigned long)g_dev->GetDeviceRemovedReason());
            fflush(stdout);
            return -1;
        }
    }
    if (g_slow) {
        Sleep(200);
    }
    auto t1 = std::chrono::high_resolution_clock::now();
    return std::chrono::duration<double, std::milli>(t1 - t0).count();
}

static ID3D12Resource* buffer(UINT64 size, D3D12_HEAP_TYPE heap, D3D12_RESOURCE_STATES st,
                              D3D12_RESOURCE_FLAGS fl = D3D12_RESOURCE_FLAG_NONE) {
    D3D12_HEAP_PROPERTIES hp = {};
    hp.Type = heap;
    D3D12_RESOURCE_DESC d = {};
    d.Dimension = D3D12_RESOURCE_DIMENSION_BUFFER;
    d.Width = size;
    d.Height = 1;
    d.DepthOrArraySize = 1;
    d.MipLevels = 1;
    d.SampleDesc.Count = 1;
    d.Layout = D3D12_TEXTURE_LAYOUT_ROW_MAJOR;
    d.Flags = fl;
    ID3D12Resource* r = nullptr;
    CHK(g_dev->CreateCommittedResource(&hp, D3D12_HEAP_FLAG_NONE, &d, st, nullptr, IID_PPV_ARGS(&r)));
    return r;
}

static void barrier(ID3D12GraphicsCommandList* l, ID3D12Resource* r, D3D12_RESOURCE_STATES a,
                    D3D12_RESOURCE_STATES b) {
    D3D12_RESOURCE_BARRIER br = {};
    br.Type = D3D12_RESOURCE_BARRIER_TYPE_TRANSITION;
    br.Transition.pResource = r;
    br.Transition.Subresource = D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES;
    br.Transition.StateBefore = a;
    br.Transition.StateAfter = b;
    l->ResourceBarrier(1, &br);
}

static void uav_barrier(ID3D12GraphicsCommandList* l, ID3D12Resource* r) {
    D3D12_RESOURCE_BARRIER br = {};
    br.Type = D3D12_RESOURCE_BARRIER_TYPE_UAV;
    br.UAV.pResource = r;
    l->ResourceBarrier(1, &br);
}

// Equal, allowing +-1 per byte: unorm conversion of 0.5 may give 0x7f or 0x80.
static bool near_eq(uint32_t a, uint32_t b) {
    for (int s = 0; s < 32; s += 8) {
        int d = (int)((a >> s) & 0xff) - (int)((b >> s) & 0xff);
        if (d < -1 || d > 1) return false;
    }
    return true;
}

// Counts words in readback buffer `rb` (n words) that differ from want(i) (by more than 1 per byte if `tol`).
template <class F>
static size_t check_rb(ID3D12Resource* rb, size_t n, F want, uint32_t* first = nullptr, bool tol = false) {
    void* p = nullptr;
    D3D12_RANGE rr = {0, n * 4};
    CHK(rb->Map(0, &rr, &p));
    const uint32_t* w = (const uint32_t*)p;
    size_t bad = 0;
    for (size_t i = 0; i < n; i++)
        if (tol ? !near_eq(w[i], want(i)) : w[i] != want(i)) bad++;
    if (first) {
        first[0] = w[0];
        first[1] = w[1];
        first[2] = w[n - 1];
    }
    D3D12_RANGE wr = {0, 0};
    rb->Unmap(0, &wr);
    return bad;
}

static void result(const char* test, size_t bad, size_t n, double ms, const uint32_t* f) {
    printf("%-7s %s: %zu wrong of %zu (first %x %x last %x), %.2f ms\n", test, bad ? "FAIL" : "ok", bad, n, f[0],
           f[1], f[2], ms);
    if (bad) g_fail++;
    fflush(stdout);
}

static const char* kCs =
    "RWStructuredBuffer<uint> o : register(u0);\n"
    "[numthreads(256,1,1)] void main(uint3 id : SV_DispatchThreadID) { o[id.x] = id.x * 3 + 7; }\n";

// "d3d11": D3D11 device at the highest feature level the driver gives (explicit list: the default list stops at
// 11_0), then ClearRenderTargetView + readback, the compute shader through a staging copy, and a VRAM copy.
static int run_d3d11(IDXGIAdapter1* nv) {
    const D3D_FEATURE_LEVEL want[] = {D3D_FEATURE_LEVEL_12_1, D3D_FEATURE_LEVEL_12_0, D3D_FEATURE_LEVEL_11_1,
                                      D3D_FEATURE_LEVEL_11_0};
    ID3D11Device* d = nullptr;
    ID3D11DeviceContext* c = nullptr;
    D3D_FEATURE_LEVEL got = (D3D_FEATURE_LEVEL)0;
    HRESULT hr = D3D11CreateDevice(nv, D3D_DRIVER_TYPE_UNKNOWN, nullptr, 0, want, 4, D3D11_SDK_VERSION, &d, &got, &c);
    printf("d3d11 device 0x%08lx: feature level %x\n", (unsigned long)hr, got);
    if (FAILED(hr)) return 2;
    D3D11_FEATURE_DATA_D3D11_OPTIONS2 o2 = {};
    d->CheckFeatureSupport(D3D11_FEATURE_D3D11_OPTIONS2, &o2, sizeof(o2));
    printf("d3d11 options2: tiled %d typedUAV %d ROVs %d conservative %d\n", o2.TiledResourcesTier,
           o2.TypedUAVLoadAdditionalFormats, o2.ROVsSupported, o2.ConservativeRasterizationTier);
    fflush(stdout);
    auto wait_idle = [&]() {
        D3D11_QUERY_DESC qd = {D3D11_QUERY_EVENT, 0};
        ID3D11Query* q = nullptr;
        d->CreateQuery(&qd, &q);
        c->End(q);
        BOOL done = FALSE;
        auto t0 = std::chrono::high_resolution_clock::now();
        while (c->GetData(q, &done, sizeof(done), 0) != S_OK || !done) {
            if (std::chrono::duration<double>(std::chrono::high_resolution_clock::now() - t0).count() > 5) {
                printf("HANG d3d11 query, removed reason 0x%08lx\n", (unsigned long)d->GetDeviceRemovedReason());
                fflush(stdout);
                q->Release();
                return false;
            }
        }
        q->Release();
        return true;
    };
    auto ms_since = [](std::chrono::high_resolution_clock::time_point t0) {
        return std::chrono::duration<double, std::milli>(std::chrono::high_resolution_clock::now() - t0).count();
    };
    // rtv: clear a 512x512 RGBA8 target, copy to staging, check every texel.
    {
        D3D11_TEXTURE2D_DESC td = {512, 512, 1, 1, DXGI_FORMAT_R8G8B8A8_UNORM, {1, 0}, D3D11_USAGE_DEFAULT,
                                   D3D11_BIND_RENDER_TARGET, 0, 0};
        ID3D11Texture2D* t = nullptr;
        ID3D11Texture2D* st = nullptr;
        if (FAILED(d->CreateTexture2D(&td, nullptr, &t))) return 2;
        td.Usage = D3D11_USAGE_STAGING;
        td.BindFlags = 0;
        td.CPUAccessFlags = D3D11_CPU_ACCESS_READ;
        if (FAILED(d->CreateTexture2D(&td, nullptr, &st))) return 2;
        ID3D11RenderTargetView* rtv = nullptr;
        if (FAILED(d->CreateRenderTargetView(t, nullptr, &rtv))) return 2;
        auto t0 = std::chrono::high_resolution_clock::now();
        const float col[4] = {1.0f, 0.5f, 0.0f, 1.0f};
        c->ClearRenderTargetView(rtv, col);
        c->CopyResource(st, t);
        if (!wait_idle()) return 3;
        double ms = ms_since(t0);
        D3D11_MAPPED_SUBRESOURCE m = {};
        if (FAILED(c->Map(st, 0, D3D11_MAP_READ, 0, &m))) return 2;
        size_t bad = 0;
        uint32_t f[3] = {0, 0, 0};
        for (UINT y = 0; y < 512; y++) {
            const uint32_t* row = (const uint32_t*)((const uint8_t*)m.pData + (size_t)y * m.RowPitch);
            for (UINT x = 0; x < 512; x++) {
                if (y == 0 && x < 2) f[x] = row[x];
                if (y == 511 && x == 511) f[2] = row[x];
                if (row[x] != 0xff0080ffu && row[x] != 0xff007fffu) bad++;
            }
        }
        c->Unmap(st, 0);
        result("d11-rtv", bad, 512 * 512, ms, f);
        rtv->Release();
        st->Release();
        t->Release();
    }
    // cs: the compute shader into a 16 MiB structured buffer, copied to staging.
    {
        const UINT N = 4u << 20;
        ID3DBlob* cs = nullptr;
        ID3DBlob* err = nullptr;
        if (FAILED(D3DCompile(kCs, strlen(kCs), "cs", nullptr, nullptr, "main", "cs_5_0", 0, 0, &cs, &err))) {
            printf("FAIL d3d11 cs compile\n");
            return 2;
        }
        ID3D11ComputeShader* sh = nullptr;
        if (FAILED(d->CreateComputeShader(cs->GetBufferPointer(), cs->GetBufferSize(), nullptr, &sh))) return 2;
        D3D11_BUFFER_DESC bd = {N * 4, D3D11_USAGE_DEFAULT, D3D11_BIND_UNORDERED_ACCESS, 0,
                                D3D11_RESOURCE_MISC_BUFFER_STRUCTURED, 4};
        ID3D11Buffer* b = nullptr;
        if (FAILED(d->CreateBuffer(&bd, nullptr, &b))) return 2;
        D3D11_BUFFER_DESC sd = {N * 4, D3D11_USAGE_STAGING, 0, D3D11_CPU_ACCESS_READ, 0, 0};
        ID3D11Buffer* sb = nullptr;
        if (FAILED(d->CreateBuffer(&sd, nullptr, &sb))) return 2;
        ID3D11UnorderedAccessView* uav = nullptr;
        D3D11_UNORDERED_ACCESS_VIEW_DESC ud = {};
        ud.Format = DXGI_FORMAT_UNKNOWN;
        ud.ViewDimension = D3D11_UAV_DIMENSION_BUFFER;
        ud.Buffer.NumElements = N;
        if (FAILED(d->CreateUnorderedAccessView(b, &ud, &uav))) return 2;
        auto t0 = std::chrono::high_resolution_clock::now();
        c->CSSetShader(sh, nullptr, 0);
        c->CSSetUnorderedAccessViews(0, 1, &uav, nullptr);
        c->Dispatch(N / 256, 1, 1);
        c->CopyResource(sb, b);
        if (!wait_idle()) return 3;
        double ms = ms_since(t0);
        D3D11_MAPPED_SUBRESOURCE m = {};
        if (FAILED(c->Map(sb, 0, D3D11_MAP_READ, 0, &m))) return 2;
        const uint32_t* v = (const uint32_t*)m.pData;
        size_t bad = 0;
        for (UINT i = 0; i < N; i++) bad += v[i] != i * 3 + 7;
        uint32_t f[3] = {v[0], v[1], v[N - 1]};
        c->Unmap(sb, 0);
        result("d11-cs", bad, N, ms, f);
        // bench: VRAM -> VRAM copy of the 16 MiB buffer, 64 times.
        ID3D11Buffer* b2 = nullptr;
        bd.MiscFlags = 0;
        bd.StructureByteStride = 0;
        bd.BindFlags = D3D11_BIND_SHADER_RESOURCE;
        if (SUCCEEDED(d->CreateBuffer(&bd, nullptr, &b2))) {
            c->CopyResource(b2, b);
            wait_idle();
            t0 = std::chrono::high_resolution_clock::now();
            for (int i = 0; i < 64; i++) c->CopyResource(i & 1 ? b : b2, i & 1 ? b2 : b);
            if (wait_idle()) {
                double t = ms_since(t0);
                printf("bench d3d11 VRAM copy 64 x 16 MiB: %.2f ms = %.1f GB/s\n", t, 64.0 * N * 4 / t / 1e6);
            }
            b2->Release();
        }
        uav->Release();
        sb->Release();
        b->Release();
        sh->Release();
    }
    printf("%s (%d failed)\n", g_fail ? "FAIL" : "PASS", g_fail);
    return g_fail ? 1 : 0;
}

// "tdr": hang the GPU on purpose (a D3D11 compute shader that loops for minutes) and report how the device is
// removed. Run the normal checks afterwards to see the driver recovered without a reboot.
static int run_tdr(IDXGIAdapter1* nv) {
    static const char* kHang =
        "RWStructuredBuffer<uint> o : register(u0);\n"
        "[numthreads(64,1,1)] void main(uint3 id : SV_DispatchThreadID) {\n"
        "  uint v = o[id.x];\n"
        "  [loop] for (uint i = 0; i < 0x7fffffff; i++) { v = v * 1664525u + 1013904223u;"
        " if (v == 0x12345678u && i == 7u) break; }\n"
        "  o[id.x] = v; }\n";
    const D3D_FEATURE_LEVEL want[] = {D3D_FEATURE_LEVEL_11_0};
    ID3D11Device* d = nullptr;
    ID3D11DeviceContext* c = nullptr;
    if (FAILED(D3D11CreateDevice(nv, D3D_DRIVER_TYPE_UNKNOWN, nullptr, 0, want, 1, D3D11_SDK_VERSION, &d, nullptr, &c)))
        return 2;
    ID3DBlob* cs = nullptr;
    ID3DBlob* err = nullptr;
    if (FAILED(D3DCompile(kHang, strlen(kHang), "hang", nullptr, nullptr, "main", "cs_5_0", 0, 0, &cs, &err))) {
        printf("FAIL tdr compile %s\n", err ? (const char*)err->GetBufferPointer() : "");
        return 2;
    }
    ID3D11ComputeShader* sh = nullptr;
    if (FAILED(d->CreateComputeShader(cs->GetBufferPointer(), cs->GetBufferSize(), nullptr, &sh))) return 2;
    D3D11_BUFFER_DESC bd = {65536 * 4, D3D11_USAGE_DEFAULT, D3D11_BIND_UNORDERED_ACCESS, 0,
                            D3D11_RESOURCE_MISC_BUFFER_STRUCTURED, 4};
    ID3D11Buffer* b = nullptr;
    if (FAILED(d->CreateBuffer(&bd, nullptr, &b))) return 2;
    D3D11_UNORDERED_ACCESS_VIEW_DESC ud = {};
    ud.Format = DXGI_FORMAT_UNKNOWN;
    ud.ViewDimension = D3D11_UAV_DIMENSION_BUFFER;
    ud.Buffer.NumElements = 65536;
    ID3D11UnorderedAccessView* uav = nullptr;
    if (FAILED(d->CreateUnorderedAccessView(b, &ud, &uav))) return 2;
    c->CSSetShader(sh, nullptr, 0);
    c->CSSetUnorderedAccessViews(0, 1, &uav, nullptr);
    c->Dispatch(1024, 1, 1);
    D3D11_QUERY_DESC qd = {D3D11_QUERY_EVENT, 0};
    ID3D11Query* q = nullptr;
    d->CreateQuery(&qd, &q);
    c->End(q);
    c->Flush();
    auto t0 = std::chrono::high_resolution_clock::now();
    BOOL done = FALSE;
    HRESULT hr = S_FALSE;
    double s = 0;
    while (true) {
        hr = c->GetData(q, &done, sizeof(done), 0);
        s = std::chrono::duration<double>(std::chrono::high_resolution_clock::now() - t0).count();
        if ((hr == S_OK && done) || FAILED(hr) || FAILED(d->GetDeviceRemovedReason()) || s > 30) break;
        Sleep(10);
    }
    printf("tdr: GetData 0x%08lx done %d after %.2f s, removed reason 0x%08lx\n", (unsigned long)hr, done, s,
           (unsigned long)d->GetDeviceRemovedReason());
    fflush(stdout);
    // Expected: DXGI_ERROR_DEVICE_HUNG (0x887a0006) or DEVICE_RESET (0x887a0007) within a few seconds.
    HRESULT rr = d->GetDeviceRemovedReason();
    return (rr == (HRESULT)0x887a0006 || rr == (HRESULT)0x887a0007) ? 0 : 1;
}

// "oversub [n]": n D3D11 buffers of 256 MiB (default 64 = 16 GiB, more than the VRAM), each cleared to its own
// value on the GPU, then each checked (first, middle and last MiB) in creation order: VidMm has to evict
// buffers to system memory and bring them back with their contents.
static int run_oversub(IDXGIAdapter1* nv, int n) {
    const D3D_FEATURE_LEVEL want[] = {D3D_FEATURE_LEVEL_11_0};
    ID3D11Device* d = nullptr;
    ID3D11DeviceContext* c = nullptr;
    if (FAILED(D3D11CreateDevice(nv, D3D_DRIVER_TYPE_UNKNOWN, nullptr, 0, want, 1, D3D11_SDK_VERSION, &d, nullptr, &c)))
        return 2;
    const UINT SZ = 256u << 20, MB = 1u << 20;
    std::vector<ID3D11Buffer*> bufs;
    auto t0 = std::chrono::high_resolution_clock::now();
    for (int i = 0; i < n; i++) {
        D3D11_BUFFER_DESC bd = {SZ, D3D11_USAGE_DEFAULT, D3D11_BIND_UNORDERED_ACCESS, 0,
                                D3D11_RESOURCE_MISC_BUFFER_ALLOW_RAW_VIEWS, 0};
        ID3D11Buffer* b = nullptr;
        HRESULT hr = d->CreateBuffer(&bd, nullptr, &b);
        if (FAILED(hr)) {
            printf("oversub: CreateBuffer %d = 0x%08lx (stopping at %d MiB)\n", i, (unsigned long)hr, i * 256);
            break;
        }
        D3D11_UNORDERED_ACCESS_VIEW_DESC ud = {};
        ud.Format = DXGI_FORMAT_R32_TYPELESS;
        ud.ViewDimension = D3D11_UAV_DIMENSION_BUFFER;
        ud.Buffer.NumElements = SZ / 4;
        ud.Buffer.Flags = D3D11_BUFFER_UAV_FLAG_RAW;
        ID3D11UnorderedAccessView* uav = nullptr;
        if (FAILED(d->CreateUnorderedAccessView(b, &ud, &uav))) return 2;
        const UINT v[4] = {0xa5000000u | (UINT)i, 0, 0, 0};
        c->ClearUnorderedAccessViewUint(uav, v);
        uav->Release();
        bufs.push_back(b);
        if ((i & 7) == 7) c->Flush();
    }
    D3D11_BUFFER_DESC sd = {3 * MB, D3D11_USAGE_STAGING, 0, D3D11_CPU_ACCESS_READ, 0, 0};
    ID3D11Buffer* st = nullptr;
    if (FAILED(d->CreateBuffer(&sd, nullptr, &st))) return 2;
    double fill_s = std::chrono::duration<double>(std::chrono::high_resolution_clock::now() - t0).count();
    size_t bad_bufs = 0;
    for (size_t i = 0; i < bufs.size(); i++) {
        const UINT offs[3] = {0, SZ / 2, SZ - MB};
        for (int k = 0; k < 3; k++) {
            D3D11_BOX box = {offs[k], 0, 0, offs[k] + MB, 1, 1};
            c->CopySubresourceRegion(st, 0, k * MB, 0, 0, bufs[i], 0, &box);
        }
        D3D11_MAPPED_SUBRESOURCE m = {};
        HRESULT hr = c->Map(st, 0, D3D11_MAP_READ, 0, &m);
        if (FAILED(hr)) {
            printf("oversub: Map %zu = 0x%08lx removed 0x%08lx\n", i, (unsigned long)hr,
                   (unsigned long)d->GetDeviceRemovedReason());
            return 1;
        }
        const uint32_t* p = (const uint32_t*)m.pData;
        size_t bad = 0;
        for (UINT j = 0; j < 3 * MB / 4; j++) bad += p[j] != (0xa5000000u | (UINT)i);
        if (bad) {
            if (bad_bufs < 8) printf("oversub: buffer %zu: %zu wrong (first %08x)\n", i, bad, p[0]);
            bad_bufs++;
        }
        c->Unmap(st, 0);
    }
    double all_s = std::chrono::duration<double>(std::chrono::high_resolution_clock::now() - t0).count();
    DXGI_QUERY_VIDEO_MEMORY_INFO li = {}, nl = {};
    IDXGIAdapter3* a3 = nullptr;
    if (SUCCEEDED(nv->QueryInterface(IID_PPV_ARGS(&a3)))) {
        a3->QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, &li);
        a3->QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_NON_LOCAL, &nl);
    }
    printf("oversub: %zu x 256 MiB, fill %.1f s, total %.1f s, %zu buffers wrong; local usage %llu MiB of budget %llu,"
           " non-local %llu MiB\n", bufs.size(), fill_s, all_s, bad_bufs, (unsigned long long)li.CurrentUsage >> 20,
           (unsigned long long)li.Budget >> 20, (unsigned long long)nl.CurrentUsage >> 20);
    printf("%s\n", bad_bufs || bufs.empty() ? "FAIL" : "PASS");
    for (auto b : bufs) b->Release();
    return bad_bufs ? 1 : 0;
}

int main(int argc, char** argv) {
    bool bench = argc > 1 && !strcmp(argv[1], "bench");
    g_slow = argc > 1 && !strcmp(argv[1], "slow");
    IDXGIFactory4* fac = nullptr;
    CHK(CreateDXGIFactory2(0, IID_PPV_ARGS(&fac)));
    IDXGIAdapter1* ad = nullptr;
    IDXGIAdapter1* nv = nullptr;
    for (UINT i = 0; fac->EnumAdapters1(i, &ad) != DXGI_ERROR_NOT_FOUND; i++) {
        DXGI_ADAPTER_DESC1 d;
        ad->GetDesc1(&d);
        printf("adapter %u: %ls ven %04x dev %04x vram %llu MiB shared %llu MiB flags %x\n", i, d.Description,
               d.VendorId, d.DeviceId, (unsigned long long)d.DedicatedVideoMemory >> 20,
               (unsigned long long)d.SharedSystemMemory >> 20, d.Flags);
        if (d.VendorId == 0x10de && !nv) nv = ad;
        else ad->Release();
    }
    if (!nv) {
        printf("FAIL no NVIDIA adapter\n");
        return 2;
    }
    if (argc > 1 && !strcmp(argv[1], "d3d11")) return run_d3d11(nv);
    if (argc > 1 && !strcmp(argv[1], "tdr")) return run_tdr(nv);
    if (argc > 1 && !strcmp(argv[1], "oversub")) return run_oversub(nv, argc > 2 ? atoi(argv[2]) : 64);
    if (argc > 1 && !strcmp(argv[1], "dump")) {
        DXGI_ADAPTER_DESC1 d;
        nv->GetDesc1(&d);
        D3DKMT_OPENADAPTERFROMLUID oa = {};
        oa.AdapterLuid = d.AdapterLuid;
        NTSTATUS st = D3DKMTOpenAdapterFromLuid(&oa);
        printf("open adapter 0x%08lx\n", (unsigned long)st);
        std::vector<uint8_t> b(0xcdf8, 0);
        uint32_t hdr[4] = {0x4144564e /*NVDA*/, 0x00010004, 0xcdf8, 0x2a2a564e /*NV**/};
        memcpy(b.data(), hdr, 16);
        D3DKMT_QUERYADAPTERINFO qa = {};
        qa.hAdapter = oa.hAdapter;
        qa.Type = KMTQAITYPE_UMDRIVERPRIVATE;
        qa.pPrivateDriverData = b.data();
        qa.PrivateDriverDataSize = (UINT)b.size();
        st = D3DKMTQueryAdapterInfo(&qa);
        auto rd = [&](size_t o) { uint32_t v; memcpy(&v, &b[o], 4); return v; };
        printf("query 0x%08lx: sig %08x ver %08x status %u devid %x venDev %08x arch %x impl %x rev %x\n",
               (unsigned long)st, rd(0), rd(4), rd(0x10), rd(0x30), rd(0x3c), rd(0xec), rd(0xf0), rd(0xf4));
        printf("sm count %u smArch %x warps %u lanes %u isa %x 189f %x cc9c %x cca4 %x ccb4 %x ccf4 %x\n", rd(0x22f),
               rd(0x24f), rd(0x257), rd(0x2d7), rd(0x1893), rd(0x189f), rd(0xcc9c), rd(0xcca4), rd(0xccb4), rd(0xccf4));
        printf("nodes %u classes %u:", rd(0x77ff), rd(0xb998));
        for (uint32_t i = 0; i < rd(0xb998) && i < 24; i++) printf(" %x", rd(0xb99c + i * 4));
        printf("\nname %ls branch %s drv %u\n", (const wchar_t*)&b[0xccf8], (const char*)&b[0xcd78], rd(0xbcc0));
        fflush(stdout);
    }
    HRESULT hr12 = D3D12CreateDevice(nv, D3D_FEATURE_LEVEL_11_0, IID_PPV_ARGS(&g_dev));
    if (FAILED(hr12) || (argc > 1 && !strcmp(argv[1], "diag"))) {
        printf("D3D12CreateDevice = 0x%08lx\n", (unsigned long)hr12);
        ID3D11Device* d11 = nullptr;
        D3D_FEATURE_LEVEL got = (D3D_FEATURE_LEVEL)0;
        HRESULT hr11 = D3D11CreateDevice(nv, D3D_DRIVER_TYPE_UNKNOWN, nullptr, 0, nullptr, 0, D3D11_SDK_VERSION, &d11,
                                         &got, nullptr);
        printf("D3D11CreateDevice = 0x%08lx level %x\n", (unsigned long)hr11, got);
        HMODULE mods[512];
        DWORD need = 0;
        EnumProcessModules(GetCurrentProcess(), mods, sizeof(mods), &need);
        for (DWORD i = 0; i < need / sizeof(HMODULE); i++) {
            wchar_t path[MAX_PATH];
            GetModuleFileNameW(mods[i], path, MAX_PATH);
            if (wcsstr(path, L"nv") || wcsstr(path, L"NV") || wcsstr(path, L"d3d") || wcsstr(path, L"D3D"))
                printf("  module %ls\n", path);
        }
        const wchar_t* tryl[] = {L"nvwgf2umx.dll", L"nvldumdx.dll", L"nvgpucomp64.dll"};
        for (auto n : tryl) {
            HMODULE h = LoadLibraryW(n);
            wchar_t path[MAX_PATH] = L"";
            if (h) GetModuleFileNameW(h, path, MAX_PATH);
            printf("  LoadLibrary %ls: %s err %lu %ls\n", n, h ? "ok" : "FAIL", h ? 0ul : GetLastError(), path);
        }
        fflush(stdout);
        if (FAILED(hr12)) return 2;
    }
    D3D_FEATURE_LEVEL lv[] = {D3D_FEATURE_LEVEL_12_2, D3D_FEATURE_LEVEL_12_1, D3D_FEATURE_LEVEL_12_0,
                              D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0};
    D3D12_FEATURE_DATA_FEATURE_LEVELS fl = {5, lv};
    g_dev->CheckFeatureSupport(D3D12_FEATURE_FEATURE_LEVELS, &fl, sizeof(fl));
    D3D12_FEATURE_DATA_SHADER_MODEL sm = {D3D_SHADER_MODEL_6_6};
    g_dev->CheckFeatureSupport(D3D12_FEATURE_SHADER_MODEL, &sm, sizeof(sm));
    printf("device ok: max feature level %x, shader model %x\n", fl.MaxSupportedFeatureLevel, sm.HighestShaderModel);
    fflush(stdout);

    Q cq = make_q(D3D12_COMMAND_LIST_TYPE_COPY, "copy");
    Q dq = make_q(D3D12_COMMAND_LIST_TYPE_DIRECT, "direct");
    Q kq = make_q(D3D12_COMMAND_LIST_TYPE_COMPUTE, "compute");

    const size_t N = 4u << 20;  // words (16 MiB)
    const UINT64 B = N * 4;
    ID3D12Resource* up = buffer(B, D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ);
    ID3D12Resource* rb = buffer(B, D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_STATE_COPY_DEST);
    ID3D12Resource* vb = buffer(B, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_STATE_COMMON,
                                D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS);
    {
        void* p;
        D3D12_RANGE r0 = {0, 0};
        CHK(up->Map(0, &r0, &p));
        for (size_t i = 0; i < N; i++) ((uint32_t*)p)[i] = (uint32_t)(i ^ 0x5a5a0000);
        up->Unmap(0, nullptr);
    }
    uint32_t f[3];
    auto pat = [](size_t i) { return (uint32_t)(i ^ 0x5a5a0000); };

    // 1 + 2: copies (a buffer in COMMON state is promoted by copies on any queue and decays after).
    for (Q* q : {&cq, &dq}) {
        begin(*q);
        q->l->CopyBufferRegion(vb, 0, up, 0, B);
        double ms = run(*q);
        if (ms < 0) return 3;
        begin(*q);
        q->l->CopyBufferRegion(rb, 0, vb, 0, B);
        double ms2 = run(*q);
        if (ms2 < 0) return 3;
        result(q == &cq ? "copy" : "direct", check_rb(rb, N, pat, f), N, ms + ms2, f);
    }

    // 3: UAV clear on the compute queue.
    ID3D12DescriptorHeap *gpuh = nullptr, *cpuh = nullptr;
    {
        D3D12_DESCRIPTOR_HEAP_DESC hd = {D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV, 1,
                                         D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE, 0};
        CHK(g_dev->CreateDescriptorHeap(&hd, IID_PPV_ARGS(&gpuh)));
        hd.Flags = D3D12_DESCRIPTOR_HEAP_FLAG_NONE;
        CHK(g_dev->CreateDescriptorHeap(&hd, IID_PPV_ARGS(&cpuh)));
        D3D12_UNORDERED_ACCESS_VIEW_DESC ud = {};
        ud.Format = DXGI_FORMAT_R32_UINT;
        ud.ViewDimension = D3D12_UAV_DIMENSION_BUFFER;
        ud.Buffer.NumElements = (UINT)N;
        g_dev->CreateUnorderedAccessView(vb, nullptr, &ud, gpuh->GetCPUDescriptorHandleForHeapStart());
        g_dev->CreateUnorderedAccessView(vb, nullptr, &ud, cpuh->GetCPUDescriptorHandleForHeapStart());
        begin(kq);
        kq.l->SetDescriptorHeaps(1, &gpuh);
        barrier(kq.l, vb, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
        UINT v[4] = {0xc1ea0123, 0, 0, 0};
        kq.l->ClearUnorderedAccessViewUint(gpuh->GetGPUDescriptorHandleForHeapStart(),
                                           cpuh->GetCPUDescriptorHandleForHeapStart(), vb, v, 0, nullptr);
        barrier(kq.l, vb, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COMMON);
        double ms = run(kq);
        if (ms < 0) return 3;
        begin(cq);
        cq.l->CopyBufferRegion(rb, 0, vb, 0, B);
        if (run(cq) < 0) return 3;
        result("uav", check_rb(rb, N, [](size_t) { return 0xc1ea0123u; }, f), N, ms, f);
    }

    // 4: render target clear (3D engine), copied to a readback buffer.
    {
        const UINT W = 512, H = 512;
        D3D12_HEAP_PROPERTIES hp = {D3D12_HEAP_TYPE_DEFAULT};
        D3D12_RESOURCE_DESC td = {};
        td.Dimension = D3D12_RESOURCE_DIMENSION_TEXTURE2D;
        td.Width = W;
        td.Height = H;
        td.DepthOrArraySize = 1;
        td.MipLevels = 1;
        td.Format = DXGI_FORMAT_R8G8B8A8_UNORM;
        td.SampleDesc.Count = 1;
        td.Flags = D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET;
        ID3D12Resource* tex = nullptr;
        CHK(g_dev->CreateCommittedResource(&hp, D3D12_HEAP_FLAG_NONE, &td, D3D12_RESOURCE_STATE_RENDER_TARGET, nullptr,
                                           IID_PPV_ARGS(&tex)));
        ID3D12DescriptorHeap* rh = nullptr;
        D3D12_DESCRIPTOR_HEAP_DESC hd = {D3D12_DESCRIPTOR_HEAP_TYPE_RTV, 1, D3D12_DESCRIPTOR_HEAP_FLAG_NONE, 0};
        CHK(g_dev->CreateDescriptorHeap(&hd, IID_PPV_ARGS(&rh)));
        g_dev->CreateRenderTargetView(tex, nullptr, rh->GetCPUDescriptorHandleForHeapStart());
        D3D12_PLACED_SUBRESOURCE_FOOTPRINT fp;
        UINT64 total = 0;
        g_dev->GetCopyableFootprints(&td, 0, 1, 0, &fp, nullptr, nullptr, &total);
        begin(dq);
        float c[4] = {1.0f, 0.0f, 0.5f, 1.0f};  // RGBA8 -> 0xff80'00ff
        dq.l->ClearRenderTargetView(rh->GetCPUDescriptorHandleForHeapStart(), c, 0, nullptr);
        barrier(dq.l, tex, D3D12_RESOURCE_STATE_RENDER_TARGET, D3D12_RESOURCE_STATE_COPY_SOURCE);
        D3D12_TEXTURE_COPY_LOCATION dst = {}, src = {};
        dst.pResource = rb;
        dst.Type = D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT;
        dst.PlacedFootprint = fp;
        src.pResource = tex;
        src.Type = D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX;
        src.SubresourceIndex = 0;
        dq.l->CopyTextureRegion(&dst, 0, 0, 0, &src, nullptr);
        double ms = run(dq);
        if (ms < 0) return 3;
        // row pitch 2048 = W*4, so the footprint is dense
        size_t n = (size_t)W * H;
        result("rtv", check_rb(rb, n, [](size_t) { return 0xff8000ffu; }, f, true), n, ms, f);
    }

    // 5 + 6: compute shader, direct and compute queues.
    ID3D12RootSignature* rs = nullptr;
    ID3D12PipelineState* pso = nullptr;
    {
        ID3DBlob *cs = nullptr, *err = nullptr;
        HRESULT hr = D3DCompile(kCs, strlen(kCs), "cs", nullptr, nullptr, "main", "cs_5_0", 0, 0, &cs, &err);
        if (FAILED(hr)) {
            printf("FAIL D3DCompile 0x%08lx %s\n", (unsigned long)hr, err ? (const char*)err->GetBufferPointer() : "");
            return 2;
        }
        D3D12_ROOT_PARAMETER rp = {};
        rp.ParameterType = D3D12_ROOT_PARAMETER_TYPE_UAV;
        rp.Descriptor.ShaderRegister = 0;
        rp.ShaderVisibility = D3D12_SHADER_VISIBILITY_ALL;
        D3D12_ROOT_SIGNATURE_DESC rd = {1, &rp, 0, nullptr, D3D12_ROOT_SIGNATURE_FLAG_NONE};
        ID3DBlob* sig = nullptr;
        CHK(D3D12SerializeRootSignature(&rd, D3D_ROOT_SIGNATURE_VERSION_1, &sig, &err));
        CHK(g_dev->CreateRootSignature(0, sig->GetBufferPointer(), sig->GetBufferSize(), IID_PPV_ARGS(&rs)));
        D3D12_COMPUTE_PIPELINE_STATE_DESC pd = {};
        pd.pRootSignature = rs;
        pd.CS = {cs->GetBufferPointer(), cs->GetBufferSize()};
        CHK(g_dev->CreateComputePipelineState(&pd, IID_PPV_ARGS(&pso)));
        printf("pso ok (DXBC %zu bytes)\n", (size_t)cs->GetBufferSize());
        fflush(stdout);
    }
    for (Q* q : {&dq, &kq}) {
        // zero first so a dispatch that does nothing is caught
        begin(cq);
        cq.l->CopyBufferRegion(vb, 0, up, 0, B);
        if (run(cq) < 0) return 3;
        begin(*q, pso);
        q->l->SetComputeRootSignature(rs);
        barrier(q->l, vb, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
        q->l->SetComputeRootUnorderedAccessView(0, vb->GetGPUVirtualAddress());
        q->l->Dispatch((UINT)(N / 256), 1, 1);
        barrier(q->l, vb, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COMMON);
        double ms = run(*q);
        if (ms < 0) return 3;
        begin(cq);
        cq.l->CopyBufferRegion(rb, 0, vb, 0, B);
        if (run(cq) < 0) return 3;
        result(q == &dq ? "cs" : "cs-c", check_rb(rb, N, [](size_t i) { return (uint32_t)(i * 3 + 7); }, f), N, ms,
               f);
    }

    if (bench) {
        const UINT64 BB = 256ull << 20;
        ID3D12Resource* a = buffer(BB, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_STATE_COMMON);
        ID3D12Resource* b = buffer(BB, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_STATE_COMMON);
        for (Q* q : {&cq, &dq}) {
            double best = 1e9;
            for (int i = 0; i < 6; i++) {
                begin(*q);
                for (int k = 0; k < 4; k++) q->l->CopyBufferRegion(k & 1 ? a : b, 0, k & 1 ? b : a, 0, BB);
                double ms = run(*q);
                if (ms < 0) return 3;
                if (i && ms < best) best = ms;
            }
            printf("bench %s queue VRAM copy 4 x 256 MiB: %.2f ms = %.1f GB/s (read + write %.1f)\n", q->name, best,
                   4.0 * BB / best / 1e6, 8.0 * BB / best / 1e6);
        }
        double best = 1e9;
        for (int i = 0; i < 50; i++) {
            begin(kq, pso);
            kq.l->SetComputeRootSignature(rs);
            kq.l->SetComputeRootUnorderedAccessView(0, vb->GetGPUVirtualAddress());
            kq.l->Dispatch(1, 1, 1);
            double ms = run(kq);
            if (ms < 0) return 3;
            if (ms < best) best = ms;
        }
        printf("bench dispatch round trip (submit + fence wait, CPU wall): best %.1f us\n", best * 1000);
        fflush(stdout);
    }
    printf("%s (%d failed)\n", g_fail ? "FAIL" : "PASS", g_fail);
    return g_fail ? 1 : 0;
}
