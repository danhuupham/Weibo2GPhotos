$ErrorActionPreference = 'Stop'
New-Item -ItemType Directory -Force -Path models | Out-Null
$dest = "models/$env:YUNET_MODEL"
Invoke-WebRequest -Uri "https://github.com/opencv/opencv_zoo/raw/47534e27c9851bb1128ccc0102f1145e27f23f98/models/face_detection_yunet/$env:YUNET_MODEL" -OutFile $dest
