# Git bundled with Crab Desktop

Git is a separate command-line program, copyright the Git contributors.
You may copy, modify and redistribute Git under GNU GPL version 2. See
[COPYING](COPYING) for the full license and disclaimer of warranty.
Crab's Apache-2.0 license applies to the Crab build script (see
[source/Apache-2.0.txt](source/Apache-2.0.txt)). No additional restrictions
apply to the GPL programs. Upstream notices are preserved in the sources.

## Corresponding source and installation

Copy this directory to a writable location without spaces. Keep the
`source` directory and remove `bin`, `libexec` and `share` in your copy.
On Windows, save `bin/sh.exe` first. Run `cd source` and
`bash build-git.sh` to unpack the original upstream archives, compile
Git and install the same layout into the parent directory. Use a C
compiler, GNU Make, Bash, tar, gzip and xz. On macOS use Xcode Command
Line Tools. On Linux install the zlib and libcurl development packages.
On Windows use MSYS2 UCRT64 with GCC, Make, CMake and Ninja.

Windows includes zlib and libcurl linked into Git tools. See
[zlib-LICENSE](zlib-LICENSE) and [curl-COPYING](curl-COPYING).
The separate shell is BusyBox for Windows, copyright the BusyBox and
busybox-w32 contributors, distributed under GNU GPL version 2 without
warranty. See [busybox-LICENSE](busybox-LICENSE). Restore `bin/sh.exe`
or extract the included busybox-w32 source archive on a POSIX system
with MinGW-w64. In the extracted directory run `make mingw64_defconfig`
and `make` for x64. For ARM64 use `mingw64a_defconfig`. See the upstream
`examples/mswin-build` scripts for the release build. Copy the resulting
busybox.exe to `bin/sh.exe`.

Add the rebuilt `bin` directory to PATH and run `git --version`.
Keep the complete sources, notices and build script with redistributions.
