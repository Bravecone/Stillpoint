# Building

## Tools

- Windows 11, x64
- [Rust](https://rustup.rs). `rust-toolchain.toml` selects the version by itself
- Visual Studio Build Tools with the C++ workload, and a Windows SDK (for the linker and `rc.exe`)
- PowerShell 7 for the scripts

## Build, test, package

```powershell
cargo fetch --locked
cargo test --workspace --locked
pwsh -NoProfile -File .\scripts\build-release.ps1    # target\release\stillpoint.exe, stillpoint-settings.exe
pwsh -NoProfile -File .\scripts\package.ps1          # dist\packages\*.zip, dist\Stillpoint-portable\
```

`cargo build --release` is enough for trying a change. `build-release.ps1` also builds in the C runtime, keeps local paths out of the programs, and checks that they contain no networking library.

The tests use generated pictures and sound instead of the screen, the microphone, and the clipboard (`.cargo\config.toml`). `target\release\stillpoint.exe --verify-e2e 25` tests capture, overlay, editor, and shortcuts with the finished program.

Without a graphics card, Windows draws with the processor, as on GitHub's computers. To run the editor's tests that way: `$env:STILLPOINT_TEST_SOFTWARE_GRAPHICS = '1'; cargo test -p stillpoint-overlay`.

**Beside an installed Stillpoint.** Only one ordinary Stillpoint runs at a time. A build with `$env:STILLPOINT_CHANNEL = 'dev'` has its own settings, startup entry, and lock. `scripts\deploy-dev.ps1` puts it into `dist\Stillpoint-dev\` and starts it.

**Installing your own build.** Unpack the portable package and choose Settings → General → **Install on this computer**, or run `scripts\install.ps1` in the source folder. Both act on your real installation. The scripts `status.ps1`, `restart.ps1`, `rollback.ps1`, and `uninstall.ps1` belong to it.

## More tests

These use the finished programs, on invisible desktops and in temporary folders. Each script explains its parameters in its first lines. They need Python 3, and the recorder tests `ffmpeg`, `ffprobe`, and `recprobe.exe`:

```powershell
cargo build --release --locked --manifest-path prototypes\recording\Cargo.toml
```

| Script in `scripts\` | Tests |
|---|---|
| `editor-window-test.py`, `settings-window-test.py` | The windows of the editor and Settings |
| `hotkey-tray-test.py`, `lifecycle-test.py`, `coexistence-test.py` | Shortcuts, starts and ends, two copies side by side |
| `recording-tests.py`, `recording-tray-test.py`, `recording-frame-test.py` | The recorder with synthetic content |
| `scrolling-tray-test.py` | A scrolling capture of an invented page, from the menu to the editor |
| `setup-test.py`, `tests\installer-tests.ps1` | Installing, updating, going back, removing |
| `hotkey-admin-test.py` | What Windows delivers over administrator windows. **Changes the visible desktop for some seconds** |
| `sound-device-test.py` | Real sound devices. **Its part `real` uses your microphone** |

## Version numbers

`0.11.0+git.1a2b3c4` is the version and the commit. The programs also have a number with four parts, for example `0.11.0.120`. The last part is the number of commits plus the number in `build-number-base.txt`, so it needs a full clone. A build with uncommitted changes is marked `dirty`.

## Reproducible builds

The same commit with the same tools gives the same programs and packages, byte for byte, so a download can be checked against the source.

1. Look at `release-manifest.json` in the package. `source_commit` and `build_tools` name the commit, the compiler, the C++ tools, and the Windows SDK.
2. Clone that commit in full, then run `cargo fetch --locked`, `scripts\build-release.ps1`, and `scripts\package.ps1`.
3. Compare the SHA-256 values with those in the manifest and in `SHA256SUMS.txt`.

| Cause of differences | Handled by |
|---|---|
| Link time and debug ID | Linker option `/Brepro` |
| Folder and user name in the programs | `--remap-path-prefix` |
| Libraries, Rust version | `Cargo.lock` with `--locked`, `rust-toolchain.toml` |
| Line endings | `.gitattributes` turns conversion off |
| Dates and order in the zip | Fixed in `package.ps1`. Package with PowerShell 7; Windows PowerShell 5.1 compresses differently |

The C++ tools and the Windows SDK are not pinned. With other versions of them the programs differ.

## Checks on GitHub

`.github\workflows\build.yml` runs after every push: private data and secrets in the repository, known vulnerabilities and licences of the libraries (`deny.toml`), and the unit tests. Started by hand or for a version tag, it also builds the packages. It publishes nothing.

After a change of `Cargo.lock`, run `scripts\notices.ps1` to renew `THIRD-PARTY-NOTICES.txt`.
