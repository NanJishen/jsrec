# 本目录是 windows-capture 2.0.1 的本地副本（MIT，见 LICENCE）

上游：https://github.com/NiiightmareXD/windows-capture

相对上游 2.0.1 的改动（仅此而已）：

1. `src/encoder.rs`：`VideoSettingsBuilder` 新增 `hardware(bool)`（默认 `true`），
   用于 `MediaTranscoder::SetHardwareAccelerationEnabled`。上游把它写死为 `true`，无法切换 CPU 软件编码。
2. 删除了 `examples/` 及 `Cargo.toml` 中对应的 `[[example]]` 条目（精简体积，不影响库本身）。
