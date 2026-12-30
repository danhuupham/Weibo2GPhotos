# Third-party notices

## Model Context Protocol

The CLI's local MCP server uses the [official Rust SDK](https://github.com/modelcontextprotocol/rust-sdk).
Its [upstream license and transition notice](licenses/runtime/rmcp/LICENSE.txt)
are included in every distribution and in the portable Windows executable.

## Studio fonts

Studio bundles the following font families under the SIL Open Font License
1.1. Each row links to the upstream source and the license bundled with that family.

| Family (upstream source) | License notice |
| --- | --- |
| [Be Vietnam Pro](https://github.com/google/fonts/tree/d50d12f162efc7bde4ce60f64b03949c56c9f317/ofl/bevietnampro) | [OFL 1.1](crates/w2g-studio-core/assets/fonts/BeVietnamPro-OFL.txt) |
| [Crimson Pro](https://github.com/google/fonts/tree/d50d12f162efc7bde4ce60f64b03949c56c9f317/ofl/crimsonpro) | [OFL 1.1](crates/w2g-studio-core/assets/fonts/CrimsonPro-OFL.txt) |
| [IBM Plex Sans](https://github.com/IBM/plex) | [OFL 1.1](crates/w2g-studio-core/assets/fonts/OFL.txt) |
| [Lexend](https://github.com/google/fonts/tree/d50d12f162efc7bde4ce60f64b03949c56c9f317/ofl/lexend) | [OFL 1.1](crates/w2g-studio-core/assets/fonts/Lexend-OFL.txt) |
| [Lora](https://github.com/google/fonts/tree/d50d12f162efc7bde4ce60f64b03949c56c9f317/ofl/lora) | [OFL 1.1](crates/w2g-studio-core/assets/fonts/Lora-OFL.txt) |
| [Space Mono](https://github.com/google/fonts/tree/d50d12f162efc7bde4ce60f64b03949c56c9f317/ofl/spacemono) | [OFL 1.1](crates/w2g-studio-core/assets/fonts/SpaceMono-OFL.txt) |

## YuNet

The application [downloads and verifies YuNet](crates/w2g-media/src/yunet.rs)
when needed. See the
[upstream model directory](https://github.com/opencv/opencv_zoo/tree/47534e27c9851bb1128ccc0102f1145e27f23f98/models/face_detection_yunet)
for its license and attribution.

## GPUI Kit agent skills

The `gpui-kit` and `gpui-kit-design-guides` directories under `.agents/skills/`
are vendored without modifications from
[Longbridge GPUI Kit at the pinned revision](https://github.com/longbridge/gpui-kit/tree/583d0e22bb34e6f215dc55a0c04407766da0ef38/skills).
They are distributed under the upstream
[Apache License, Version 2.0](licenses/gpui-kit-APACHE-2.0.txt).

## Studio theme palettes

The palettes in `crates/w2g-studio-core/assets/themes/` are based on
[GPUI Kit v1.1.0 at commit `69b14e8f8481e4e675b179c38dfff33e29b304f5`](https://github.com/longbridge/gpui-kit/tree/69b14e8f8481e4e675b179c38dfff33e29b304f5/themes).
Aurora, Ayu, Catppuccin and Solarized are unmodified. The other four packs
adapt interface colors for text, focus and status contrast. Mellifluous also
leaves the Kit shadow setting alone. Syntax colors and attribution are unchanged. Longbridge's theme files and adaptations are covered by the
[Apache License, Version 2.0](licenses/gpui-kit-APACHE-2.0.txt). The original
palette authors and their license notices are listed separately below.

| Palette family | Original source | License notice |
| --- | --- | --- |
| Aurora | [Longbridge's Aurora Light](https://github.com/longbridge/gpui-kit/blob/69b14e8f8481e4e675b179c38dfff33e29b304f5/themes/aurora.json) | [Longbridge — Apache-2.0](licenses/gpui-kit-APACHE-2.0.txt) |
| Ayu | [Ayu by Ike Ku](https://github.com/ayu-theme/vscode-ayu/tree/91839e8a9dfa78d61e58dbcf9b52272a01fee66a), [Zed Industries adaptation](https://github.com/zed-industries/zed/tree/e62dd2a0e584154886ff86cc1e9e3e060558b977/assets/themes/ayu) | [Original MIT](licenses/themes/ayu-original-MIT.txt), [Zed's adjacent MIT notice](licenses/themes/ayu-zed-MIT.txt) |
| Catppuccin | [Catppuccin palette](https://github.com/catppuccin/palette/tree/92708db0a438b0ed16bc48c3be7e74e2e1620aac) | [Catppuccin — MIT](licenses/themes/catppuccin-MIT.txt) |
| Solarized | [Ethan Schoonover's Solarized](https://github.com/altercation/solarized/tree/36b451b6a3851bc0fe7310c8db5885a6c9949e3a) | [Ethan Schoonover — MIT](licenses/themes/solarized-MIT.txt) |
| Everforest | [Upstream palette](https://github.com/sainnhe/everforest/tree/755cfac99d7390ca5c23de120a5145267e73f496) | [MIT](licenses/themes/everforest-LICENSE.txt) |
| Flexoki | [Upstream palette](https://github.com/kepano/flexoki/tree/8d723bac4a9ac46adfdf99d42155286977aac72a) | [MIT](licenses/themes/flexoki-LICENSE.txt) |
| Mellifluous | [Upstream palette](https://github.com/ramojus/mellifluous.nvim/tree/ec0575bdb63594c5e7fba6eb9607b009aa1fb74e) | [MIT](licenses/themes/mellifluous-LICENSE.txt) |
| Tokyo Night | [Original VS Code palette](https://github.com/tokyo-night/tokyo-night-vscode-theme/tree/7c0f11eaef322f293621ca7befe462214b7ea468), [Neovim adaptation](https://github.com/folke/tokyonight.nvim/tree/590951094a8f0b422b17c45788500fd719de86aa) | [Enkia — MIT](licenses/themes/tokyonight-original-MIT.txt), [Folke Lemaitre — Apache-2.0](licenses/themes/tokyonight-LICENSE.txt) |

Distributions that bundle these fonts or palettes must include the applicable license
texts and attribution notices, not only a link to this repository.

## Inference runtimes

Current Windows and GNU/Linux x86_64 builds statically link [ONNX Runtime
1.31.0](https://github.com/microsoft/onnxruntime/tree/402979ac1bef89dcd55add41eaa7277c407599eb).
The native WebGPU builds use the unmodified Dawn library from the
[ort-sys 2.0.0-rc.15 distribution](https://docs.rs/crate/ort-sys/2.0.0-rc.15/source/build/download/dist.tsv).
See [ONNX Runtime's license](licenses/runtime/onnxruntime/LICENSE.txt) and
[its third-party notices](licenses/runtime/onnxruntime/ThirdPartyNotices.txt).
The bundled Dawn library and headers retain their [pinned upstream license](crates/w2g-native-webgpu/include/LICENSE).
The single Windows EXE also carries the matching DirectX Shader Compiler
(`dxcompiler.dll`, 1.9.0.1, source [397ffb22](https://github.com/microsoft/DirectXShaderCompiler/tree/397ffb2264b4650c97b2418ec9a0f07228719317));
see the [DXC license](licenses/runtime/dxc/LICENSE.txt) and
[third-party notices](licenses/runtime/dxc/ThirdPartyNotices.txt).
Use `weibo2gphotos.exe --licenses` for its embedded notices.

The older-Windows compatibility ZIP ships the unmodified x64 `DirectML.dll`
from the locked build, matching the [Microsoft.AI.DirectML 1.15.4 redistributable](https://www.nuget.org/packages/Microsoft.AI.DirectML/1.15.4).
See [Microsoft's DirectML terms](licenses/runtime/directml/LICENSE.txt),
[code license](licenses/runtime/directml/LICENSE-CODE.txt), and [third-party notices](licenses/runtime/directml/ThirdPartyNotices.txt).
These components retain their own terms; they are not relicensed under the project's MIT license.
