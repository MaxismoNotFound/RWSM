# Third-party notices

The Apache-2.0 license at the repository root covers original RWSM code and
documentation, not third-party works. Keep upstream notices and license terms
with copies or modifications of those works. Do not remove an upstream notice
or replace it with RWSM's copyright. Community media and third-party artwork
are excluded from the default source-code license unless separately stated.

## Main components

| Component | Source / reference | License and notices |
| --- | --- | --- |
| reims-vgpu, including reims-ctl/reims-util | [steelbrain/reims-vgpu](https://github.com/steelbrain/reims-vgpu), baseline `26fbaaa67` | `GPL-2.0-or-later OR LGPL-3.0-or-later`; [upstream notice](LICENSES/third-party/reims-vgpu-NOTICE.txt). QEMU and dependencies have separate terms. |
| metal2vulkan | [steelbrain/metal2vulkan](https://github.com/steelbrain/metal2vulkan), baseline `2b45a18b5` | `GPL-2.0-or-later OR LGPL-3.0-or-later`; [upstream notice](LICENSES/third-party/metal2vulkan-NOTICE.txt). |
| QEMU / QEMU integration | [steelbrain/qemu-reims-vgpu](https://github.com/steelbrain/qemu-reims-vgpu); baseline and compatibility patch references in [QEMU-SOURCES.txt](packaging/patches/QEMU-SOURCES.txt) | [QEMU LICENSE](LICENSES/third-party/QEMU-LICENSE.txt) and [COPYING](LICENSES/third-party/QEMU-COPYING.txt). Individual files, firmware and libraries may have additional terms. |
| maclator | [linuxkid473/maclator](https://github.com/linuxkid473/maclator), local reference `2d2f5b3ea1a327b9c90872ddac7be7c6011e1ee8` | MIT; copyright Vihaan Nathan. [License](LICENSES/third-party/maclator-LICENSE.txt). |
| rebar | [OverlordDev/rebar](https://github.com/OverlordDev/rebar), local reference `4b233da0410c73cf2eb7539df545a3d5b33a74c7` | MIT; copyright OverlordDev. [License](LICENSES/third-party/rebar-LICENSE.txt). |
| Rust crates in RWSM's programs: windows, windows-reactor and the windows-* crates they use, windows-sys, windows-link, serde_json, serde_core, itoa, memchr, zmij | [crates.io](https://crates.io); versions in [Cargo.lock](src/Cargo.lock) | MIT, most of them `MIT OR Apache-2.0` (memchr: `Unlicense OR MIT`). [Licenses](LICENSES/third-party/Rust-crates-LICENSES.txt). |
| `src/vendor/windows-reactor`: `windows-reactor` 0.101.0 with looping animations added ([changes](src/vendor/windows-reactor/RWSM-CHANGES.md)) | [microsoft/windows-rs](https://github.com/microsoft/windows-rs), `crates/libs/reactor`, commit `ac9f713f12ba61f08ad93636c7b5d602988b8320` | `MIT OR Apache-2.0`. [Licenses](LICENSES/third-party/Rust-crates-LICENSES.txt). |
| WinUI 3 / Windows App SDK runtime 2.6.4: the Microsoft.*, WinUI and related DLLs, `.pri` files and language folders in `bin` | [microsoft/WindowsAppSDK](https://github.com/microsoft/WindowsAppSDK), from [NuGet](https://www.nuget.org/packages/Microsoft.WindowsAppSDK.Runtime/2.6.4) | [Microsoft Software License Terms](https://www.nuget.org/packages/Microsoft.WindowsAppSDK.Runtime/2.6.4/License); distributed unmodified as part of RWSM. |
| Microsoft.Web.WebView2.Core.dll, part of that runtime | [NuGet](https://www.nuget.org/packages/Microsoft.Web.WebView2/1.0.4078.44) | [BSD-style license](LICENSES/third-party/WebView2-LICENSE.txt); copyright Microsoft Corporation. |
| EDK2 firmware | [tianocore/edk2](https://github.com/tianocore/edk2) | Multiple upstream notices; packaged firmware notices are supplied as `licenses/edk2-licenses.txt`. |
| OpenCore | [acidanthera/OpenCorePkg](https://github.com/acidanthera/OpenCorePkg), acquired by runtime setup | Retains its upstream license and notices. It is not relicensed as RWSM code. |
| Liberator, downloaded on demand for the experimental macOS 27 build | [nullmoth/liberator](https://github.com/nullmoth/liberator); pinned release and SHA-256 values in [rwsm27-build.sh](src/rwsm-guest/macos27/rwsm27-build.sh) | PolyForm Noncommercial 1.0.0; copyright and terms remain with nullmoth/upstream. Downloaded separately from its official release, not relicensed under RWSM's Apache-2.0 license. |

The reference revisions identify the inspected local upstream checkouts, not
a claim that every earlier or later RWSM installer contains exactly those builds.
Release maintainers must record the actual upstream revisions and patches used.
Transitive Rust crates, QEMU DLLs and firmware retain their individual licenses;
this table is not an exhaustive software bill of materials.

## Redistributing a build

- Include RWSM's `LICENSE`, `NOTICE`, this document and the applicable upstream
  notices and complete license texts. The packager must fail if its required
  notice bundle is missing, instead of silently omitting it.
- For GPL/LGPL components, satisfy their applicable corresponding-source and
  modification/relinking requirements. A link to an unrelated latest checkout
  is not a substitute for the sources and patches corresponding to a binary.
- Keep the QEMU source/patch references with the release. Check obligations for
  all additional dependencies and any newly bundled binaries before shipping.
- New contributions containing borrowed code must identify the original source,
  version/commit, license, copyright holder and modifications in the PR.

Full GPL-2.0, GPL-3.0 and LGPL-3.0 texts are in `LICENSES/third-party/`.
macOS itself is downloaded separately by setup; RWSM's code license grants no
rights to Apple's operating system or other proprietary applications.
