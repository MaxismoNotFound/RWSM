# RWSM performance

## Xcode and iOS Simulator resources

- Xcode without Simulator: at least 8 GB host RAM, with about 4 GB allocated to macOS.
- iOS Simulator: at least 16 GB host RAM, with at least 8 GB allocated to macOS;
  6 or more vCPUs are recommended for the best experience.

Leave enough memory and CPU resources for Windows. Large projects and multiple
simulator devices may need more. SSD storage is recommended.

## Graphics beside a game

macOS shares the graphics card with Windows' programs. A game that keeps the card
fully busy leaves RWSM a turn about every 60 ms, so macOS becomes slow and can
stand still for a second or more. Limit the game's frame rate, or close it.

## Setup and platform differences

A complete initial setup on an SSD-equipped, hardware-accelerated x64 PC is
estimated at 40–60 minutes including the download, with substantial variation.

Windows on ARM PCs isn't supported.
Physical AMD validation coverage remains limited; diagnostic reports help
identify platform-specific failures.
