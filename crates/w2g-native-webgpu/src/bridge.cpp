// Use the typed public Dawn API. Never reinterpret an OS adapter's index as a Dawn index.
// The selected object creates the device synchronously before the snapshot is released.
#include <dawn/native/DawnNative.h>
#include "slot.hpp"
#include <algorithm>
#include <cstdint>
#include <memory>
#include <string>
#include <vector>

namespace {
struct Entry {
    dawn::native::Adapter adapter;
    uint32_t vendor, device;
    std::string name, slot;
};
struct Snapshot {
    // Entries hold borrowed adapters and must be destroyed before their owning instance.
    std::unique_ptr<dawn::native::Instance> instance;
    std::vector<Entry> entries;
};
struct Device {
    wgpu::Instance instance;
    wgpu::Device device;
    uint32_t actual_vendor, actual_device;
    std::string actual_slot;
};

std::unique_ptr<Snapshot> scan() {
    auto s = std::make_unique<Snapshot>();
    const auto wait = wgpu::InstanceFeatureName::TimedWaitAny;
    wgpu::InstanceDescriptor desc{};
    desc.requiredFeatures = &wait;
    desc.requiredFeatureCount = 1;
    s->instance = std::make_unique<dawn::native::Instance>(&desc);
    if (!s->instance->Get()) return nullptr;
    // Match the pinned ORT backend. allow_unsafe_apis exposes the native
    // ImplicitDeviceSynchronization feature ORT requires on external devices.
    const char* toggles[] = { "use_dxc", "allow_unsafe_apis", "decompose_uniform_buffers" };
    wgpu::DawnTogglesDescriptor t{};
    t.enabledToggles = toggles; t.enabledToggleCount = std::size(toggles);
    wgpu::RequestAdapterOptions options{};
    options.nextInChain = &t;
#ifdef _WIN32
    options.backendType = wgpu::BackendType::D3D12;
#else
    options.backendType = wgpu::BackendType::Vulkan;
#endif
    options.powerPreference = wgpu::PowerPreference::HighPerformance;
    for (const auto& adapter : s->instance->EnumerateAdapters(&options)) {
        wgpu::Adapter api(adapter.Get());
        wgpu::AdapterInfo info;
        if (api.GetInfo(&info) != wgpu::Status::Success ||
            (info.adapterType != wgpu::AdapterType::DiscreteGPU &&
             info.adapterType != wgpu::AdapterType::IntegratedGPU) ||
            !api.HasFeature(wgpu::FeatureName::ImplicitDeviceSynchronization)) continue;
        // Prefer the actual hardware description; driver and vendor strings alone are not names.
        std::string name{std::string_view(info.device)};
        if (name.empty()) name = std::string_view(info.description);
        if (name.empty()) continue;
        s->entries.push_back({adapter, info.vendorID, info.deviceID, std::move(name), adapter_slot(api)});
    }
    return s;
}

std::unique_ptr<Device> open(const Snapshot& s, size_t i) {
    auto adapter = s.entries.at(i).adapter;
    wgpu::Adapter api(adapter.Get());
    wgpu::Limits limits;
    if (api.GetLimits(&limits) != wgpu::Status::Success) return nullptr;
    // Request only the compute limits used by YuNet; validation and device loss
    // remain enabled. No validation-disabling or FP16 optimization toggles.
    wgpu::Limits requested;
    requested.maxBindGroups = limits.maxBindGroups;
    requested.maxComputeWorkgroupStorageSize = limits.maxComputeWorkgroupStorageSize;
    requested.maxComputeWorkgroupsPerDimension = limits.maxComputeWorkgroupsPerDimension;
    requested.maxStorageBuffersPerShaderStage = limits.maxStorageBuffersPerShaderStage;
    requested.maxStorageBufferBindingSize = limits.maxStorageBufferBindingSize;
    requested.maxBufferSize = limits.maxBufferSize;
    requested.maxComputeInvocationsPerWorkgroup = limits.maxComputeInvocationsPerWorkgroup;
    requested.maxComputeWorkgroupSizeX = limits.maxComputeWorkgroupSizeX;
    requested.maxComputeWorkgroupSizeY = limits.maxComputeWorkgroupSizeY;
    requested.maxComputeWorkgroupSizeZ = limits.maxComputeWorkgroupSizeZ;
    const auto sync = wgpu::FeatureName::ImplicitDeviceSynchronization;
    wgpu::DeviceDescriptor desc;
    desc.requiredLimits = &requested;
    desc.requiredFeatures = &sync;
    desc.requiredFeatureCount = 1;
    auto gpu = wgpu::Device::Acquire(adapter.CreateDevice(&desc));
    if (!gpu) return nullptr;
    // Independently verify the created device, not merely the adapter we requested.
    // Reject a driver/runtime mismatch rather than presenting it as the selected GPU.
    wgpu::AdapterInfo actual;
    const auto& expected = s.entries.at(i);
    const auto actual_adapter = gpu.GetAdapter();
    const auto actual_slot = adapter_slot(actual_adapter);
    if (actual_slot != expected.slot || gpu.GetAdapterInfo(&actual) != wgpu::Status::Success ||
        actual_adapter.Get() != adapter.Get() ||
        actual.vendorID != expected.vendor || actual.deviceID != expected.device) return nullptr;
    // Both handles retain refs; the UI/other detectors may acquire independent devices.
    return std::make_unique<Device>(Device{wgpu::Instance(s.instance->Get()), std::move(gpu), actual.vendorID, actual.deviceID, actual_slot});
}
}

extern "C" {
Snapshot* w2g_dawn_scan() noexcept { try { return scan().release(); } catch (...) { return nullptr; } }
size_t w2g_dawn_count(const Snapshot* s) noexcept { return s->entries.size(); }
const char* w2g_dawn_info(const Snapshot* s, size_t i, uint32_t* vendor, uint32_t* device, const char** slot) noexcept {
    if (i >= s->entries.size()) return nullptr;
    const auto& e = s->entries[i]; *vendor = e.vendor; *device = e.device; *slot = e.slot.c_str(); return e.name.c_str();
}
Device* w2g_dawn_open(const Snapshot* s, size_t i) noexcept {
    try { return open(*s, i).release(); } catch (...) { return nullptr; }
}
uintptr_t w2g_dawn_instance(const Device* d) noexcept { return reinterpret_cast<uintptr_t>(d->instance.Get()); }
uintptr_t w2g_dawn_device(const Device* d) noexcept { return reinterpret_cast<uintptr_t>(d->device.Get()); }
const char* w2g_dawn_identity(const Device* d, uint32_t* vendor, uint32_t* device) noexcept {
    *vendor = d->actual_vendor; *device = d->actual_device; return d->actual_slot.c_str();
}
void w2g_dawn_drop_scan(Snapshot* s) noexcept { delete s; }
void w2g_dawn_drop_device(Device* d) noexcept { delete d; }
}
