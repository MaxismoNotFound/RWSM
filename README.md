<a id="readme-top"></a>

[![Contributors][contributors-shield]][contributors-url]
[![Forks][forks-shield]][forks-url]
[![Stargazers][stars-shield]][stars-url]
[![Issues][issues-shield]][issues-url]
[![Apache-2.0 License][license-shield]][license-url]

<br />
<div align="center">
  <img src="assets/branding/rwsm-icon.png" alt="RWSM icon" width="96" height="96">

  <h3 align="center">RWSM</h3>

  <p align="center">
    Rust Windows Subsystem for macOS: Mac apps in their own windows on Windows.
    <br />
    <a href="https://github.com/MaxismoNotFound/RWSM/issues/new/choose">Report Bug</a>
    &middot;
    <a href="https://github.com/MaxismoNotFound/RWSM/issues/new/choose">Request Feature</a>
  </p>
</div>

<details>
  <summary>Table of Contents</summary>
  <ol>
    <li>
      <a href="#about-the-project">About The Project</a>
      <ul>
        <li><a href="#built-with">Built With</a></li>
      </ul>
    </li>
    <li>
      <a href="#getting-started">Getting Started</a>
      <ul>
        <li><a href="#prerequisites">Prerequisites</a></li>
        <li><a href="#installation">Installation</a></li>
      </ul>
    </li>
    <li><a href="#usage">Usage</a></li>
    <li><a href="#roadmap">Roadmap</a></li>
    <li><a href="#contributing">Contributing</a></li>
    <li><a href="#license">License</a></li>
    <li><a href="#contact">Contact</a></li>
    <li><a href="#acknowledgments">Acknowledgments</a></li>
  </ol>
</details>

## About The Project

RWSM runs macOS in the background and shows Mac apps as Windows windows. Its service, command line and launcher are written in Rust, and its window is native WinUI 3.

<p align="right">(<a href="#readme-top">back to top</a>)</p>

### Built With

* [![Rust][rust-shield]][rust-url]
* [![WinUI 3][winui-shield]][winui-url]
* [![QEMU][qemu-shield]][qemu-url]

<p align="right">(<a href="#readme-top">back to top</a>)</p>

## Getting Started

### Prerequisites

To run RWSM:

* Windows 10 (21H2 or newer) or Windows 11. ARM64 PCs run macOS in software emulation, which is several times slower.
* On x64: virtualization enabled in firmware, and Windows Hypervisor Platform turned on.
* At least 6 GB of RAM, a GPU with Vulkan, and an internet connection for setup.

To build it, you also need:

* Visual Studio 2022 or later (or its Build Tools) with **Desktop development with C++** and a Windows SDK
* CMake 3.25 or later
* [Rust](https://rustup.rs) 1.95 or later (stable, `x86_64-pc-windows-msvc`)

### Installation

Download `RWSM-Setup-<version>.exe` from the [Releases page](https://github.com/MaxismoNotFound/RWSM/releases), and only from there. The installer is not signed yet, so Windows SmartScreen asks before it runs.

To build from source instead:

1. Clone the repo
   ```sh
   git clone https://github.com/MaxismoNotFound/RWSM.git
   cd RWSM
   ```
2. Build and test
   ```sh
   cmake -S . -B build/native -G "Visual Studio 17 2022" -A x64
   cmake --build build/native --config Release --parallel
   ctest --test-dir build/native -C Release --output-on-failure
   ```

The programs are in `build/native/bin/Release`. Running macOS also needs the runtime files (QEMU, `reims-ctl` and firmware), which this build does not produce. [`scripts/build-reims-vgpu.ps1`](scripts/build-reims-vgpu.ps1) builds them from the patched upstream sources.

Keep the path of RWSM's folder to 58 characters or fewer; setup stops otherwise.

<p align="right">(<a href="#readme-top">back to top</a>)</p>

## Usage

1. Open RWSM and follow the setup wizard. It downloads macOS from Apple, which takes a while.
2. Add an app in the library, open a `.dmg`, `.pkg` or `.app` file, or pick a built-in app.
3. Launch it from RWSM, the Start menu or its shortcut.

macOS signs in as the user `rwsm` with a random password, shown under **Settings > Runtime password**.

<p align="right">(<a href="#readme-top">back to top</a>)</p>

## Roadmap

- [x] First release with an installer
- [ ] Test a complete macOS setup with the Rust programs
- [ ] Translate the remaining Settings texts

See the [open issues](https://github.com/MaxismoNotFound/RWSM/issues) for proposed features and known issues.

<p align="right">(<a href="#readme-top">back to top</a>)</p>

## Contributing

Contributions are welcome. Read [CONTRIBUTING.md](CONTRIBUTING.md) and the [code of conduct](CODE_OF_CONDUCT.md) first. Changes in behavior need testing with real RWSM before they are merged.

1. Fork the project
2. Create your feature branch (`git checkout -b feature/AmazingFeature`)
3. Commit your changes (`git commit -m 'Add some AmazingFeature'`)
4. Push the branch (`git push origin feature/AmazingFeature`)
5. Open a pull request

### Top contributors

<a href="https://github.com/MaxismoNotFound/RWSM/graphs/contributors">
  <img src="https://contrib.rocks/image?repo=MaxismoNotFound/RWSM" alt="Contributors" />
</a>

<p align="right">(<a href="#readme-top">back to top</a>)</p>

## License

Distributed under the Apache License 2.0. See [LICENSE](LICENSE) and [NOTICE](NOTICE). Third-party components keep their own licenses, listed in [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md). Media, app interfaces and trademarks are not relicensed.

<p align="right">(<a href="#readme-top">back to top</a>)</p>

## Contact

Project link: [https://github.com/MaxismoNotFound/RWSM](https://github.com/MaxismoNotFound/RWSM)

Get help through the [issue forms](https://github.com/MaxismoNotFound/RWSM/issues/new/choose) ([what to include](SUPPORT.md)). Report vulnerabilities privately, as described in [SECURITY.md](SECURITY.md).

<p align="right">(<a href="#readme-top">back to top</a>)</p>

## Acknowledgments

* [QEMU](https://www.qemu.org), [reims-vgpu](https://github.com/steelbrain/reims-vgpu), OpenCore and EDK2
* [windows-reactor](https://crates.io/crates/windows-reactor)
* [Best-README-Template](https://github.com/othneildrew/Best-README-Template)

RWSM is an independent project, not affiliated with Apple or Microsoft. macOS is a trademark of Apple Inc.; Windows is a trademark of Microsoft Corporation.

<p align="right">(<a href="#readme-top">back to top</a>)</p>

[contributors-shield]: https://img.shields.io/github/contributors/MaxismoNotFound/RWSM.svg?style=for-the-badge
[contributors-url]: https://github.com/MaxismoNotFound/RWSM/graphs/contributors
[forks-shield]: https://img.shields.io/github/forks/MaxismoNotFound/RWSM.svg?style=for-the-badge
[forks-url]: https://github.com/MaxismoNotFound/RWSM/network/members
[stars-shield]: https://img.shields.io/github/stars/MaxismoNotFound/RWSM.svg?style=for-the-badge
[stars-url]: https://github.com/MaxismoNotFound/RWSM/stargazers
[issues-shield]: https://img.shields.io/github/issues/MaxismoNotFound/RWSM.svg?style=for-the-badge
[issues-url]: https://github.com/MaxismoNotFound/RWSM/issues
[license-shield]: https://img.shields.io/github/license/MaxismoNotFound/RWSM.svg?style=for-the-badge
[license-url]: LICENSE
[rust-shield]: https://img.shields.io/badge/Rust-000000?style=for-the-badge&logo=rust&logoColor=white
[rust-url]: https://www.rust-lang.org
[winui-shield]: https://img.shields.io/badge/WinUI_3-0078D4?style=for-the-badge
[winui-url]: https://learn.microsoft.com/windows/apps/winui/winui3/
[qemu-shield]: https://img.shields.io/badge/QEMU-FF6600?style=for-the-badge&logo=qemu&logoColor=white
[qemu-url]: https://www.qemu.org
