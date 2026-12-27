# Third-party notices

## IBM Plex

The bundled IBM Plex fonts include their
[SIL Open Font License](crates/w2g-studio-core/assets/fonts/OFL.txt).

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

The JSON files in `crates/w2g-studio-core/assets/themes/` are unmodified copies
from
[GPUI Kit v1.1.0 at commit `69b14e8f8481e4e675b179c38dfff33e29b304f5`](https://github.com/longbridge/gpui-kit/tree/69b14e8f8481e4e675b179c38dfff33e29b304f5/themes).
Longbridge's theme files and adaptations are covered by the
[Apache License, Version 2.0](licenses/gpui-kit-APACHE-2.0.txt). The original
palette authors and their license notices are listed separately below.

| Palette family | Original source | License notice |
| --- | --- | --- |
| Aurora | [Longbridge's Aurora Light](https://github.com/longbridge/gpui-kit/blob/69b14e8f8481e4e675b179c38dfff33e29b304f5/themes/aurora.json) | [Longbridge — Apache-2.0](licenses/gpui-kit-APACHE-2.0.txt) |
| Ayu | [Ayu by Ike Ku](https://github.com/ayu-theme/vscode-ayu/tree/91839e8a9dfa78d61e58dbcf9b52272a01fee66a), [Zed Industries adaptation](https://github.com/zed-industries/zed/tree/e62dd2a0e584154886ff86cc1e9e3e060558b977/assets/themes/ayu) | [Original MIT](licenses/themes/ayu-original-MIT.txt), [Zed's adjacent MIT notice](licenses/themes/ayu-zed-MIT.txt) |
| Catppuccin | [Catppuccin palette](https://github.com/catppuccin/palette/tree/92708db0a438b0ed16bc48c3be7e74e2e1620aac) | [Catppuccin — MIT](licenses/themes/catppuccin-MIT.txt) |
| Solarized | [Ethan Schoonover's Solarized](https://github.com/altercation/solarized/tree/36b451b6a3851bc0fe7310c8db5885a6c9949e3a) | [Ethan Schoonover — MIT](licenses/themes/solarized-MIT.txt) |

Distributions that bundle these palettes must include the applicable license
texts and attribution notices, not only a link to this repository.
