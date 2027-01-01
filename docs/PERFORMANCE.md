# RWSM performance

## Memory

A new macOS gets 8 GB on PCs with 16 GB or more, 5 GB with 12 GB and 4 GB with less. One that is
already set up keeps its size. Settings > Performance changes it. Measured with macOS 26.7.5: with 8 GB,
macOS filled all of it before it swapped, and 15 apps with 12 web pages open didn't make it swap.

## Xcode and iOS Simulator resources

- Xcode without Simulator: at least 8 GB host RAM, with about 4 GB allocated to macOS.
- iOS Simulator: at least 16 GB host RAM, with at least 8 GB allocated to macOS;
  6 or more vCPUs are recommended for the best experience.

Leave enough memory and CPU resources for Windows. Large projects and multiple
simulator devices may need more. SSD storage is recommended.

## Refresh rate

With graphics acceleration, macOS runs at the refresh rate of Windows' main display, read each time
macOS starts. On a 180 Hz display, a moving test picture was shown 180 times a second in Mac mode. More pictures also
cost more: while something moves on its screen, macOS leaves its programs 10 to 25 % less of the
graphics card than at 60 Hz. A lower rate in Windows lowers it in macOS too, from its next start.

## App windows

On a graphics card, macOS gets a large hidden desktop for app windows, where RWSM keeps
them off each other. So a window that others cover on Windows keeps playing its video.
There is room for about 5 windows nearly as large as a Full HD screen, or for more smaller
ones; those without room stop while others cover them. Graphics built into the processor
and compatible graphics keep the usual desktop, where covered windows always stop.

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
