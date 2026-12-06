# The one-click tester

Help test Darner with a spare PC, no AI or command line needed. Double-click **`Darner Tester.cmd`**. It builds the
pull requests that staff have checked, benchmarks each one against `main` on your PC, and sends the score to the
Darner team. Mulder adds every score to the results post on the Darner server.

**For testing only.** The builds it makes are not meant for playing: play with your normal Darner release.

## Before you start

- You need the title (your own copy) and a PC that runs Darner.
- Install these once (the tester checks them and says what is missing):
  - [Git](https://git-scm.com/download/win)
  - [Rust](https://rustup.rs), with the Visual Studio C++ build tools it offers
  - [Python 3](https://www.python.org/downloads/), with "Add python.exe to PATH" ticked; the tester offers to install
    `numpy` and `pillow` for you
- Free disk space: about 30 GB for two builds, two shader caches and the results.

## While it runs

- Close everything else first: browser, Discord/Fluxer, game launchers, overlays, and recording or streaming software.
- Don't game, stream or download meanwhile. Don't touch the mouse, keyboard or controller until it says **Done**.
- It takes a long time: from under an hour to a few hours, depending on the PC. It builds Darner (twice for a pull
  request; the first build is the longest), then runs the game 4 times: main, PR, main, PR. The first run of each
  build loads and translates all the shaders, so it is a warm-up and is not counted. Leave it unattended.
- The tester measures what other programs use during each run: CPU, GPU and RAM, as numbers only. A run where they
  used a lot is marked **DISTURBED**, and its numbers count less.

## What it does

1. **First run only:** it asks for the title's `.exe` and a work folder (default `C:\darner-tester`; no spaces).
   It clones Darner there. If the title has never run through Darner on this PC, it starts it once: play until you
   are in the world, then close it.
2. **Picks the work:** the oldest open pull request whose *current* commit a staff member marked safe to test. The
   mark is a gtahub review or comment with `testcall-ok` and that commit's hash, from a login in `staff.txt` as it is
   on `main`. Nothing else is ever built. A pull request your PC already tested is skipped. If none is waiting,
   it stops.
3. **Builds** `main` and that commit in two folders (`--features bench-remote`), each with its own shader cache.
4. **Runs the bench kit four times:** main, PR, main, PR. Each run starts from the kit's shipped save at 1440p with
   DLSS off, flies the same city route, then closes the title and puts your own saves back. The first run of each
   build translates shaders and is slower, so the second run of each side is the one compared.
5. **Shows the result**, then asks before sending it. Your choices in the F1 menu (ray tracing and so on) apply to
   both sides; keep them the same between rounds.

## What is sent

Sending happens only after you say yes. Two files go to a staff-only channel:

- **The result** (`darner-test-*.json`):
  - the build versions and commits;
  - the settings;
  - GPU and driver, CPU and core count, RAM, and Windows version;
  - per run: fps and frame times for each part of the route, memory, and what other programs used.
- **The logs** (`darner-test-*-logs.zip`): Darner's logs from those runs, with your Windows user name, PC name and
  home folder blanked out.

Your PC's name, your user name and your folder paths are not sent. Both files also stay on your PC in
`<work folder>\results`.

## Options

Run these from a PowerShell window in this folder:

| Command | What it does |
|---|---|
| `.\tester.ps1 -DryRun` | Checks everything and says what it would test; builds and runs nothing |
| `.\tester.ps1 -Loop` | Keeps going until no marked pull request is left; it can stop asking before each send |
| `.\tester.ps1 -Pr 785` | Tests that pull request, but only if its current commit is marked |
| `.\tester.ps1 -Main` | Just `main`, two runs |
| `.\tester.ps1 -Setup` | Asks the first-run questions again |

## For staff

- To let the tester build a pull request, put `testcall-ok` and the commit hash in a gtahub review or comment, and
  only after reading that commit. A new push needs a new mark.
- `staff.txt` lists the logins whose mark counts. The tester reads it from `main`, so a pull request can't add
  itself.
- `send-to.txt` holds the webhook address, and it is not in the repository because it carries a token
  (`send-to.example.txt` shows the format). Hand testers this folder as a zip with `send-to.txt` filled in. If the
  address is abused, make a new webhook and hand out the new file. Without the file the tester still runs; it just
  keeps the results on the PC.
