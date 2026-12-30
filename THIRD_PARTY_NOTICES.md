# Third-party notices

The Apache-2.0 license at the repository root covers original RWSM code and
documentation, not third-party works. Keep upstream notices and license terms
with copies or modifications of those works. Do not remove an upstream notice
or replace it with RWSM's copyright. Community media and third-party artwork
are excluded from the default source-code license unless separately stated.

## Main components

| Component | Source / reference | License and notices |
| --- | --- | --- |
| Rust crates in RWSM's programs: windows, windows-reactor and the windows-* crates they use, windows-sys, windows-link, serde_json, serde_core, itoa, memchr, zmij, ash and libloading (Vulkan, in `rwsm-vm`), crc32fast, fatfs, flate2, plist, ruzstd, toml_edit, zip and the crates those seven use | [crates.io](https://crates.io); versions in [Cargo.lock](src/Cargo.lock) | MIT, most of them `MIT OR Apache-2.0` (memchr and byteorder: `Unlicense OR MIT`; constant_time_eq: `MIT-0`; zlib-rs: Zlib; libloading: ISC). [Licenses](LICENSES/third-party/Rust-crates-LICENSES.txt). |
| `src/vendor/windows-reactor`: `windows-reactor` 0.101.0 with looping animations added ([changes](src/vendor/windows-reactor/RWSM-CHANGES.md)) | [microsoft/windows-rs](https://github.com/microsoft/windows-rs), `crates/libs/reactor`, commit `ac9f713f12ba61f08ad93636c7b5d602988b8320` | `MIT OR Apache-2.0`. [Licenses](LICENSES/third-party/Rust-crates-LICENSES.txt). |
| WinUI 3 / Windows App SDK runtime 2.6.4: the Microsoft.*, WinUI and related DLLs, `.pri` files and language folders in `bin` | [microsoft/WindowsAppSDK](https://github.com/microsoft/WindowsAppSDK), from [NuGet](https://www.nuget.org/packages/Microsoft.WindowsAppSDK.Runtime/2.6.4) | [Microsoft Software License Terms](https://www.nuget.org/packages/Microsoft.WindowsAppSDK.Runtime/2.6.4/License); distributed unmodified as part of RWSM. |
| Microsoft.Web.WebView2.Core.dll, part of that runtime | [NuGet](https://www.nuget.org/packages/Microsoft.Web.WebView2/1.0.4078.44) | [BSD-style license](LICENSES/third-party/WebView2-LICENSE.txt); copyright Microsoft Corporation. |
| EDK2 firmware | [tianocore/edk2](https://github.com/tianocore/edk2); setup downloads Arch Linux's `edk2-ovmf` package | Multiple upstream licenses, most of it BSD-2-Clause-Patent. Not part of a release. |
| OpenCore 1.0.8 and the pictures of its boot menu | [acidanthera/OpenCorePkg](https://github.com/acidanthera/OpenCorePkg) and [OcBinaryData](https://github.com/acidanthera/OcBinaryData) commit `32500d5e`, downloaded by setup; versions and SHA-256 values in [create.rs](src/rwsm-runtime/src/vm/create.rs) | Retain their upstream licenses (OpenCorePkg: BSD-3-Clause) and notices. They are not relicensed as RWSM code. Apple's public key for its Recovery files, in [apple.rs](src/rwsm-runtime/src/vm/apple.rs), is the one that OpenCorePkg's `macrecovery` lists. |

Transitive Rust crates retain their individual licenses; this table is not an
exhaustive software bill of materials. Releases up to 0.2.9 also contained QEMU,
reims-vgpu and metal2vulkan: their notices, sources and patches are in the tags
of those releases.

## Redistributing a build

- Include RWSM's `LICENSE`, `NOTICE`, this document and the applicable upstream
  notices and complete license texts. The packager must fail if its required
  notice bundle is missing, instead of silently omitting it.
- Check obligations for all additional dependencies and any newly bundled
  binaries before shipping.
- New contributions containing borrowed code must identify the original source,
  version/commit, license, copyright holder and modifications in the PR.

macOS itself is downloaded separately by setup; RWSM's code license grants no
rights to Apple's operating system or other proprietary applications.
