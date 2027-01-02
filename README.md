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
        <li><a href="#status">Status</a></li>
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
    <li><a href="#testing">Testing</a></li>
    <li><a href="#roadmap">Roadmap</a></li>
    <li><a href="#contributing">Contributing</a></li>
    <li><a href="#license">License</a></li>
    <li><a href="#contact">Contact</a></li>
    <li><a href="#acknowledgments">Acknowledgments</a></li>
  </ol>
</details>

## About The Project

RWSM runs macOS in a hidden virtual machine and shows Mac apps as Windows windows. The virtual machine, its graphics card, the service, command line and launcher are RWSM's own code in Rust, and its window is native WinUI 3. Since 0.3.0 RWSM no longer uses QEMU.

### Status

The latest release is [0.3.2](https://github.com/MaxismoNotFound/RWSM/releases/tag/v0.3.2). RWSM is still in active development.

What works:

* macOS 26 in RWSM's own engine, installed by the setup wizard.
* Mac apps in their own Windows windows, installed from `.dmg`, `.pkg`, `.zip` or `.app` files.
* GPU acceleration: Apple's Metal shaders are translated and drawn with Vulkan on the PC's graphics card. Without a suitable GPU or driver, RWSM falls back to compatible graphics.
* macOS runs at the refresh rate of Windows' main display. With a dedicated graphics card, covered app windows keep drawing.
* Mac mode (the whole Mac desktop in one window), sleep and wake, and your Windows drives inside macOS.
* The Mac's appearance from RWSM's settings: light or dark, Liquid Glass, accent color, icon style, wallpaper and more. Changes made while macOS is off are applied when it runs again.

New in 0.3.2:

* Smoother glass effects: with Reduce transparency off, windows such as Icon Composer's with a background move with fewer stutters.

New in 0.3.1:

* Appearance settings, and settings gathered into fewer pages.
* A Mac mode switch beside the Quick desktop button on the home page. Mac mode keeps your wallpaper.
* Installing an app asks whether it also gets a desktop shortcut (Settings > General > Desktop shortcuts: ask, always or never).
* Edit mode also renames and deletes folders, and reorders the apps inside them.
* Only the Mac's pointer shows over Mac windows, and RWSM shows when macOS is shutting down.
* Fixed: a new install showed 0 GB free until a storage location was chosen. An incomplete copy of RWSM now says so.

Known limits:

* A rare macOS kernel panic is not solved yet. RWSM tells you and saves a report on the Desktop.
* Not all of Metal is supported yet (for example tessellation, ray tracing and argument buffers), so some 3D apps don't draw correctly.
* macOS 27 and Windows on ARM PCs aren't supported. If your Mac runs macOS 27, stay on 0.2.9.
* Testing has mostly been on one PC (Windows 11, GeForce RTX 4070 SUPER, Intel UHD Graphics 770). AMD hardware and Windows 10 have had little or no testing.

<p align="right">(<a href="#readme-top">back to top</a>)</p>

### Built With

* [![Rust][rust-shield]][rust-url]
* [![WinUI 3][winui-shield]][winui-url]
* [![Vulkan][vulkan-shield]][vulkan-url]

<p align="right">(<a href="#readme-top">back to top</a>)</p>

## Getting Started

### Prerequisites

To run RWSM:

* An x64 PC with Windows 10 (21H2 or newer) or Windows 11.
* Virtualization enabled in firmware, and Windows Hypervisor Platform turned on.
* At least 6 GB of RAM (16 GB or more recommended), and an internet connection for setup.
* For GPU acceleration, a GPU and driver with Vulkan 1.3.
* For real USB devices such as an iPhone or iPad (experimental), [UsbDk](https://github.com/daynix/UsbDk).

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
   cmake -S . -B build/native -A x64
   cmake --build build/native --config Release --parallel
   ctest --test-dir build/native -C Release --output-on-failure
   ```

The programs are in `build/native/bin/Release`.

macOS needs Apple's SMC key to start, which is not in this repository. Without it everything builds and tests, but macOS can't start and the release folder can't be made. Put the key in `cache/apple-smc.key` before building.

To make a folder that can run macOS, build the release folder in `dist`. It also needs Rust's macOS target, for RWSM's kernel extension:

```powershell
rustup target add x86_64-apple-darwin
```

```powershell
.\packaging\build-release.ps1 -Version 0.3.2
```

Keep the path of RWSM's folder to 58 characters or fewer (move the release folder out of the repository if needed); setup stops otherwise.

<p align="right">(<a href="#readme-top">back to top</a>)</p>

## Usage

1. Open RWSM and follow the setup wizard. It downloads macOS from Apple, which takes a while.
2. Add an app in the library, open a `.dmg`, `.pkg` or `.app` file, or pick a built-in app.
3. Launch it from RWSM, the Start menu or its shortcut.

macOS signs in as the user `rwsm` with a random password, shown under **Settings > Runtime password**.

<p align="right">(<a href="#readme-top">back to top</a>)</p>

## Testing

`cargo test` and CTest cover what can be checked without macOS. What needs a real macOS is measured with RWSM's own tools in [`tests/bench`](tests/bench):

* **MacBench** ([`macbench.rs`](tests/bench/guest/macbench.rs)) is our own benchmark and test program that runs inside macOS. It is built on Windows without Apple's SDK:
  ```sh
  rustup target add x86_64-apple-darwin
  sh tests/bench/guest/build.sh
  ```
  Copy `tests/bench/target/guest/macbench` into macOS and run it with one of these:

  | Command | What it does |
  |---|---|
  | `cpu`, `disk`, `net <host:port>` | Processor, disk and network speed |
  | `gpu` | Metal compute, upload and frame rates |
  | `triangle` | Draws with Metal and compares the result pixel by pixel |
  | `commands`, `shaders` | Sends unusual Metal calls and test shaders to RWSM's GPU |
  | `moving [seconds]` | A window that changes with every picture, to measure the frame rate |
  | `device`, `classes`, `buffer` | Looks into Apple's graphics driver and GPU memory |

* **`baseline`** measures a virtual machine from outside and inside: start, stop, key to pixel, idle CPU, memory, disk, network and graphics. It only runs on a copy of a Mac.
* **`gate`** runs the checks that engine changes have to pass on a real Mac, such as app windows, key latency and long pauses.

On the test PC (RTX 4070 SUPER, 180 Hz), a moving test picture reached 180 pictures a second, and a key press took about 10 ms to appear.

<p align="right">(<a href="#readme-top">back to top</a>)</p>

## Roadmap

- [x] RWSM's own VM engine in Rust, replacing QEMU
- [x] GPU acceleration through Vulkan
- [x] App windows at the monitor's refresh rate
- [ ] Metal 3, then Metal 4
- [ ] Signed installer
- [ ] Complete stability

See the [open issues](https://github.com/MaxismoNotFound/RWSM/issues) for proposed features and known issues.

<p align="right">(<a href="#readme-top">back to top</a>)</p>

## Contributing

Contributions are welcome. Read [CONTRIBUTING.md](CONTRIBUTING.md) and the [code of conduct](CODE_OF_CONDUCT.md) first. Changes in behavior need testing with real RWSM before they are merged.

1. Fork the project
2. Create your feature branch (`git checkout -b feature/AmazingFeature`)
3. Commit your changes (`git commit -m 'Add some AmazingFeature'`)
4. Push the branch (`git push origin feature/AmazingFeature`)
5. Open a pull request

<p align="right">(<a href="#readme-top">back to top</a>)</p>

## License

Distributed under the Apache License 2.0. See [LICENSE](LICENSE) and [NOTICE](NOTICE). Third-party components keep their own licenses, listed in [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md). Media, app interfaces and trademarks are not relicensed.

<p align="right">(<a href="#readme-top">back to top</a>)</p>

## Contact

Project link: [https://github.com/MaxismoNotFound/RWSM](https://github.com/MaxismoNotFound/RWSM)

Get help through the [issue forms](https://github.com/MaxismoNotFound/RWSM/issues/new/choose) ([what to include](SUPPORT.md)). Report vulnerabilities privately, as described in [SECURITY.md](SECURITY.md).

<p align="right">(<a href="#readme-top">back to top</a>)</p>

## Acknowledgments

* OpenCore and EDK2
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
[vulkan-shield]: https://img.shields.io/badge/Vulkan-AC162C?style=for-the-badge&logo=vulkan&logoColor=white
[vulkan-url]: https://www.vulkan.org
