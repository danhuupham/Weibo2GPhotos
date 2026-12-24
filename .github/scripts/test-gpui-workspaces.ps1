$ErrorActionPreference = 'Stop'
cargo test --locked -p weibo2gphotos --features gpui-ui-test,studio-demo --lib | Tee-Object -Variable gpuiTests
if ($LASTEXITCODE -ne 0) {
  throw "GPUI workspace tests failed."
}
if (-not ($gpuiTests -match '^test desktop::gpui_ui::.+ \.\.\. ok$')) {
  throw "No GPUI workspace tests were executed."
}
