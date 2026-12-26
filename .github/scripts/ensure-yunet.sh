#!/usr/bin/env bash
set -euo pipefail

model=face_detection_yunet_2026may.onnx
sha256=ebafce4e3c118d6554634be5c27ab333b4c047a9a8c3faf1d7cf93101c22f0f0
if [[ ! -f models/$model ]]; then
    mkdir -p models
    curl --fail --silent --show-error --location --remove-on-error \
        "https://media.githubusercontent.com/media/opencv/opencv_zoo/47534e27c9851bb1128ccc0102f1145e27f23f98/models/face_detection_yunet/$model" \
        --output "models/$model"
fi
printf '%s  models/%s\n' "$sha256" "$model" | sha256sum --check
