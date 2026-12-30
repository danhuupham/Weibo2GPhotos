// Stable preference = model at an OS-reported instance, not a serial number.
// Never persist or print a raw OS path. Absence means eligible for Auto only.
#pragma once
#include <dawn/native/DawnNative.h>
#include <string>
#ifdef _WIN32
#include <dawn/native/D3DBackend.h>
#else
#include <filesystem>
#endif

namespace {
std::string adapter_slot(const wgpu::Adapter& api) {
#ifdef _WIN32
    // Get the actual DXGI adapter underlying this Dawn adapter. A DXGI LUID
    // is boot-local: use it only to resolve the corresponding PnP interface.
    auto dxgi = dawn::native::d3d::GetDXGIAdapter(api.Get());
    DXGI_ADAPTER_DESC desc{};
    if (!dxgi || FAILED(dxgi->GetDesc(&desc))) return {};
    DISPLAYCONFIG_ADAPTER_NAME record{};
    record.header.type = DISPLAYCONFIG_DEVICE_INFO_GET_ADAPTER_NAME;
    record.header.size = sizeof(record);
    record.header.adapterId = desc.AdapterLuid;
    if (DisplayConfigGetDeviceInfo(&record.header) != ERROR_SUCCESS) return {};
    // Device interface paths are opaque; only normalize ASCII case. Encode
    // UTF-16 units losslessly so the private Rust boundary receives no NUL.
    constexpr char digits[] = "0123456789abcdef";
    std::string slot = "windows:";
    for (wchar_t c : record.adapterDevicePath) {
        if (c == 0) return slot.size() == 8 ? std::string{} : slot;
        if (c >= L'A' && c <= L'Z') c += L'a' - L'A';
        for (int shift = 12; shift >= 0; shift -= 4) slot += digits[(c >> shift) & 15];
    }
    return {};  // malformed unterminated interface name
#else
    if (!api.HasFeature(wgpu::FeatureName::AdapterPropertiesDrm)) return {};
    wgpu::AdapterPropertiesDrm drm;
    wgpu::AdapterInfo info;
    info.nextInChain = &drm;
    if (api.GetInfo(&info) != wgpu::Status::Success || (!drm.hasRender && !drm.hasPrimary)) return {};
    const auto major = drm.hasRender ? drm.renderMajor : drm.primaryMajor;
    const auto minor = drm.hasRender ? drm.renderMinor : drm.primaryMinor;
    std::error_code ec;
    namespace fs = std::filesystem;
    const auto device = fs::canonical(fs::path("/sys/dev/char") /
        (std::to_string(major) + ":" + std::to_string(minor)) / "device", ec);
    if (ec) return {};
    const auto subsystem = fs::canonical(device / "subsystem", ec);
    if (ec || subsystem != "/sys/bus/pci") return {};
    // Accept only an actual PCI endpoint, never a guessed ancestor. For a
    // platform GPU without a PCI slot, volatile DRM indices cannot identify it.
    const std::string bdf = device.filename().string();
    if (bdf.size() != 12 || bdf[4] != ':' || bdf[7] != ':' || bdf[10] != '.' ||
        bdf[11] < '0' || bdf[11] > '7') return {};
    for (size_t i = 0; i < bdf.size(); ++i) {
        if (i == 4 || i == 7 || i == 10) continue;
        const char c = bdf[i];
        if (!((c >= '0' && c <= '9') || (c >= 'a' && c <= 'f'))) return {};
    }
    return "linux:" + bdf;
#endif
}
}
