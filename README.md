# MyDaw Offline Installer

Cross-platform 100% pure-Rust offline installer for the **MyDaw** REAPER extension and configuration package, designed in the style of ReaBoot v1.2.0 (DaisyUI `dim` dark theme).

## Build

Requires only `rustc`/`cargo` (no Node.js / npm):

```bash
cargo test
cargo build --release
```

Output stub binary:
- Windows: `target/release/mydaw-offline-installer.exe`
- macOS: `target/release/mydaw-offline-installer`

## Fast Payload Stamping (No Rust Rebuild)

Attach a release payload ZIP (`UserPlugins/reaper_MyDaw_*` + `Data/MyDaw/mydaw_config_*.zip` + optional `offline_meta.json`) to a prebuilt stub in `<1s`:

```bash
# Windows (.exe)
python tools/stamp_payload.py \
  --stub mydaw-offline-stub-win64.exe \
  --payload MyDaw_Offline_win64.zip \
  --out MyDaw_Offline_Setup_win64.exe \
  --version 3.0.0 \
  --platform win64

# macOS (.app.zip — run on macOS so ad-hoc codesign stays valid)
python tools/stamp_payload.py \
  --stub mydaw-offline-stub-macos_arm64.app.zip \
  --payload MyDaw_Offline_macos_arm64.zip \
  --out MyDaw_Offline_Setup_macos_arm64.app.zip \
  --version 3.0.0 \
  --platform macos_arm64
```

## CI Stub Releases

Pushing a tag `v*` (or running the `Build MyDaw Offline Installer Stubs` workflow manually with `release_tag`) builds and tests all 3 platforms (`win64`, `macos_arm64`, `macos_x64`) and publishes the stub binaries + `stamp_payload.py` + `SHA256SUMS.txt` to GitHub Releases.

### Payload Lookup Priority
1. Appended ZIP trailer (`MYDAWZIP` 24-byte footer) inside the installer executable
2. Raw SFX-appended ZIP at the end of the executable
3. macOS `.app/Contents/Resources/payload.zip` or `MyDaw_Offline_*.zip`
4. Sidecar `payload.zip` or `MyDaw_Offline_*.zip` next to the executable
5. Interactive `.zip` file picker fallback
