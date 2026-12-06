# The one-click tester

Help Darner with your PC: no AI, no command line, nothing to build. Double-click **`Darner Tester.cmd`**. It runs the
Darner build that comes in the zip on a fixed route, measures how it runs on your PC, and sends the numbers to the
Darner team. Mulder adds every result to #benchmark-results on the Darner server, so we can see how Darner runs on
different PCs.

**For testing only.** The Darner build in the zip is not meant for playing: play with your normal Darner release.

## Two ways to test

At the start the tester asks what to test:

1. **The Darner release in the zip** (the usual choice): about 20 to 60 minutes, nothing more to download.
2. **A pull request against main**: only pull requests that staff approved for testing (a `testcall-ok` comment
   from staff with the pull request's current commit). The tester builds main and the pull request on your PC and
   runs each twice, so the board can say whether the change made Darner faster or slower. If none is waiting, it
   tests the release instead.
   - **The first time**, it lists what it needs and asks before downloading anything:
     - a private Rust, about 600 MB, from static.rust-lang.org;
     - Microsoft's C++ compiler and Windows SDK as plain files, about 1.5 GB, from Microsoft's Visual Studio
       servers. This is skipped if Visual Studio's C++ tools are already on the PC. Saying yes also accepts
       Microsoft's licence; the tester shows the link first.
     Both go into `tools\` next to `Darner Tester.cmd`. Nothing is installed into Windows and no settings change:
     delete the `tools` folder to remove them, or keep it for the next pull request.
   - The source comes as zips from gtahub; no Git needed.
   - It needs about 25 GB free in the work folder, for two builds and their shader caches.
   - The first round can take 1 to 2 hours, mostly building. Later rounds reuse most of the build.

## Before you start

- You need the title (your own copy) and a PC that runs Darner.
- **Python** is fetched by the tester the first time (about 11 MB from python.org, plus `numpy` and `pillow`). It goes
  into `tools\python` next to `Darner Tester.cmd`, not into Windows: delete the tester folder and it is gone. Keep the
  folder if you want to test again later.
- Free disk space: about 10 GB for the shader cache and the results.

## While it runs

- It takes about **20 to 60 minutes**, depending on the PC. It runs the game **twice** on the same route:
  - **run 1 is a warm-up**: it loads and translates all the shaders, so it is slow and not counted;
  - **run 2 is the measured run**.
- Close everything else first: browser, Discord/Fluxer, game launchers, overlays, and recording or streaming software.
- Don't game, stream or download meanwhile. Don't touch the mouse, keyboard or controller until it says **Done**.
- The tester measures what other programs use during each run: CPU, GPU and RAM, as numbers only. A run where they
  used a lot is marked **DISTURBED**, and its numbers count less.

## What it does

1. **First run only:** it asks for the title's own `.exe` (the one in the game folder, not `darner.exe`) and a work
   folder (default `C:\darner-tester`; no spaces). If the title has never run through Darner on this PC, it starts it
   once: play until you are in the world, then close it.
2. Each run starts from the kit's shipped save at 1440p with DLSS off, flies the same city route, then closes the
   title and puts your own saves back.
3. It **shows the result**, then asks before sending it. Your choices in the F1 menu (ray tracing and so on) apply.

## What is sent

Sending happens only after you say yes. Two files go to a staff-only channel:

- **The result** (`darner-test-*.json`):
  - the Darner build version;
  - the settings;
  - GPU and driver, CPU and core count, RAM, and Windows version;
  - for the title's drive and the work folder's drive: type (NVMe, SSD or hard disk), model, Windows' health status, free
    space, and the speed from a few-second read test (title drive) and write test (work folder). It runs just before run
    1;
  - per run: fps and frame times for each part of the route, memory, and what other programs used.
- **The logs** (`darner-test-*-logs.zip`): Darner's logs from those runs, with your Windows user name, PC name and
  home folder blanked out.

Your PC's name, your user name and your folder paths are not sent. Both files also stay on your PC in
`<work folder>\results`.

## For staff

- **The zip holds:**
  - this folder;
  - `kit\`, a copy of `tools\bench-kit` without `tester\`;
  - `darner\darner.exe`, the current release built with `--features bench-remote` (the normal release exe can't fly
    the route);
  - `darner\build.txt` (`<version> <commit>`);
  - `send-to.txt`.
- **New release:** rebuild the zip with the new release's build.
- **`send-to.txt`** holds the webhook address. It isn't in the repository because it carries a token
  (`send-to.example.txt` shows the format). If the address is abused, make a new webhook and hand out a new zip.
  Without the file the tester still runs; it just keeps the results on the PC.
- **Pull requests:** the tester's option 2 builds and compares any pull request whose current commit has a
  `testcall-ok <commit>` comment or review from a login in `$staffLogins` (`tester.ps1`: TrustNo1, Jesper-A).
  `portable_msvc.py` gets Microsoft's compiler without the Visual Studio installer. Contributors can still use the
  bench kit itself (`tools\bench-kit\README.md`).
