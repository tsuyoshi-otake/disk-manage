# disk-manage

日本語: [README.md](README.md) | When it stops midway: [docs/recovery.en.md](docs/recovery.en.md)

Two disk-operation CLIs for Windows and a GUI that wraps them (Rust).

| Tool | What it does |
|---|---|
| `partmove` | Slides a GPT partition, with its data, to another position on the same disk. For rearrangements the standard Windows features cannot do, such as shrinking D: and extending C: in a `C | recovery | D` layout |
| `ssdclone` | Clones the system disk of the running Windows to another SSD as is (for SSD migration) |
| `disk-manage-gui` | A GUI that drives the two tools above through `--json`: disk list, create/delete/format, shrink/extend, copy, split/merge, MBR ⇔ GPT conversion (including the system disk's MBR → GPT), wipe/recover, properties (drive letter/label/type/attributes. Both GPT attribute bits and MBR type/active), OS migration, partition move (with boot-time run), "Extend C:", resuming interrupted work, WinPE boot media creation, filesystem check (chkdsk/surface scan/repair), filesystem conversion (FAT32 ⇔ NTFS), cluster size change, backup to and restore from images (full/incremental, with chain display and verification), and scheduled backups (register with Task Scheduler, list, run now, remove) — as wizards with a per-screen explanation |

> [!WARNING]
> **Experimental stage (v0.x).** Correctness is verified with model checking, property-based
> tests, mutation tests, VHDX and VMware, but **the track record on physical disks is still
> small** (`allocate` (Extend C:) twice on a system disk, and `move` / `allocate` /
> `ssdclone` on an SD card over USB. Boot-time runs, the WinPE boot media and the
> system-disk GPT conversion are VMware only. See "Physical machine" under "Verification"
> below).
> Always take a backup before using it. Known limitations are in [Issues](../../issues).
>
> **This software comes with no warranty. The author accepts no liability for any damage
> arising from its use, including data loss. Use it entirely at your own risk.**

## What it can do

The aim is to perform, free and open source, **while Windows stays running** (without
rebooting into a dedicated environment), the operations people commonly get stuck on among
those commercial partition managers such as AOMEI Partition Assistant, EaseUS Partition
Master and MiniTool Partition Wizard offer in their paid editions.

| Feature | What it does | Example names in commercial products |
|---|---|---|
| **Extend C:** | Even when another partition sits right behind C: as in `C: | recovery | D:`, hands D:'s free space to C:. Slides the recovery partition in between, and D:, toward the end, and re-enables WinRE at its new position | Allocate free space / resize and move partitions |
| **Move a partition** | Slides a partition, with its data, to another position on the same disk (the GUID stays, so the BCD needs no changes) | Move partition |
| **Create / delete / format** | Creates a GPT partition in free space, formats it and assigns a drive letter; deletes a partition; overwrites a filesystem | Create / delete / format partition |
| **Copy a partition** | Clones one partition into free space on another disk. NTFS is read from a VSS snapshot, used clusters only, then read back and verified after the copy | Copy partition |
| **Backup / restore** | Saves only the used clusters of a partition into an image file in its own format (NTFS; the running C: too, via VSS). Restores as a new partition into free space on another disk, or by overwriting an existing partition | Backup / image restore |
| **Scheduled backups** | Registers with Task Scheduler to back a partition up to an image every day or week (automatic full/incremental switching, with a cap on how many chains are kept). List, run now and remove are in the GUI's "Scheduled backups" | Scheduled backup |
| **Split / merge** | Splits a partition in two by folders (shrinks it, creates a new partition behind it and moves the folders there). Joins two neighbours into one (moves the rear one's contents into a folder, deletes it and extends the front one). Each file is copied, SHA-256 verified, and only then is the original deleted | Split / merge partitions |
| **Shrink / extend a partition** | Shrinks or extends an NTFS partition in place. The filesystem and the GPT entry change together; an extend only reaches the free space immediately after it | Resize partition |
| **MBR ⇔ GPT conversion** | Switches a data disk's partition style without erasing its contents. MBR logical partitions can turn into GPT without changing position. If it stops midway the disk still reads, and a rerun finishes it. For a running Windows' system disk, only MBR → GPT (to UEFI): the conversion itself is delegated to Windows' own mbr2gpt, with checks before and verification after (experimental, CLI) | MBR/GPT conversion (no data loss) / convert system disk to GPT |
| **Wipe / recover** | Overwrites a partition or a whole disk with zeros to erase it (read-back check and TRIM included). Finds traces of deleted partitions in free space and writes the entry back | Wipe disk / partition, recover partition |
| **Migrate the OS to an SSD/HDD** | Clones the running Windows' system disk from a VSS snapshot to another disk so it boots as is. To make the clone larger, C: is extended while cloning (`--grow-c`). BitLocker data volumes are cloned still encrypted; C: is cloned as plaintext without disabling it (`--decrypt`) (experimental) | Migrate OS / clone disk |
| **Move the pagefile** | When a pagefile on D: blocks a shrink, the GUI's buttons move it to C: and restart | — |
| **Boot-time run (experimental)** | Reserves the moves and allocations a running Windows cannot do (including ones involving C:) and, on the next single restart, runs them from an image derived from WinRE, then returns to Windows | PreOS mode |
| **WinPE boot media (experimental)** | Builds a bootable WinPE containing partmove/ssdclone from the local WinRE. A rescue environment for when Windows does not start. UEFI and x64 only | — |
| **Resume interrupted work** | Records every step in one journal, so after a power loss or an error it continues where it stopped | — |
| **Drive letter / label / attributes** | Assign/remove drive letters, volume labels, GPT partition type and attribute bits (hidden/read-only/no automount), and the MBR type byte and active flag | Change drive letter / change label / partition attributes |
| **Alignment check** | Checks whether each partition sits on a 1 MiB / 4 KiB boundary, and shows the `move` command that fixes it if not | Check alignment |
| **Filesystem check / repair** | Runs chkdsk read-only on a partition's volume and returns the result (`check`). `--surface` reads the whole partition and lists the ranges that could not be read; `--repair --apply --yes` runs chkdsk /f | Error check / repair, surface test |
| **Filesystem conversion** | FAT/FAT32 → NTFS is in place via convert (`fsconvert --to ntfs`, irreversible). NTFS → FAT32 is verified staging → reformat → move back (`--to fat32 --stage`, with journal + resume) | Convert filesystem |
| **Change NTFS cluster size** | Changes an NTFS partition's cluster size in three steps — stage every file to another volume → reformat → move back (`recluster`). GPT, label and drive letters stay as they are | Change cluster size |
| **Disk list** | Shows the layout, type and usage of the disks and partitions as a diagram | Disk map |

Safety mechanisms:

- Without `--apply` it only shows the plan and writes nothing. Before writing, it asks you
  to type the end of the target disk's serial number to confirm (prevents a mistyped
  number).
- A partition move copies in an order and a width that never destroy data not yet copied,
  even when the destination overlaps the source and wherever it stops. A partition being
  moved is given a dedicated type Windows does not mount.
- The OS migration (clone) reads back and verifies every range it copied.
- If even one of the pre-checks (BitLocker, pagefile, hibernation file, shrinkable amount
  and so on) finds a problem, it reports the reason and the remedy and touches nothing.
- Correctness is checked by TLA+ model checking, property-based tests, and end-to-end runs
  on VHDX files and VMware virtual machines (see "Verification" below).

Not yet possible (the GUI's "planned" list): boot-time runs of standalone create/delete/format
operations (the CLI itself has no PreOS for them yet — only move and allocate support boot-time
runs. Split and merge are possible with the CLI's `--preos`, experimental), system-disk
GPT → MBR conversion (the MBR → GPT direction works from both the GUI and the CLI. Data disks can
go both ways with [`partmove convert`](#convert-mbr--gpt-conversion)), the offline NTFS shrink
(`partmove ntfs-shrink`, CLI only and still experimental). For these, use Windows' own
"Disk Management" or a commercial product for now.

Product names are trademarks of their owners. This software is not affiliated with those
products.

## Example: extending C: with D:'s free space (physical machine)

An example of moving 20.4 GB (19 GiB) from D: (195 GB) to C: (283 GB) on a 480 GB SATA SSD
system disk. It finished in about 27 minutes while Windows 11 stayed in use (a step that
failed on v0.3.2 was fixed in v0.3.3. See "Physical machine" under "Verification" below).

1. **Reviewing the plan.** The top is the current layout, the bottom the layout after the
   run. The regions that move are shown dashed, and the steps to run are listed in order.

   ![Plan review screen](docs/images/allocate-1-plan.png)

2. **Running.** Overall and per-step progress, speed and remaining time are shown. Windows
   stays usable while D:'s data is being copied toward the end.

   ![Running screen](docs/images/allocate-2-running.png)

3. **Near the end.** After moving the recovery partition, Windows Recovery Environment is
   re-enabled, and finally C: is extended.

   ![Screen re-enabling the recovery environment](docs/images/allocate-3-winre.png)

4. **Afterwards.** C: is now 303 GB and D: is 174 GB (the GUI shows decimal GB.
   Explorer shows C: as 282.5 GB).

   ![Disk list after completion](docs/images/allocate-4-done.png)

## Example: extending C: by another 20 GiB from the command line (physical machine)

On the same disk as above, another 20 GiB moved from D: to C: from the CLI (v0.3.3, 28.5
minutes). Run it in a **terminal opened as administrator**. The logs are reproduced as they
were (only the serial number is masked).

**1. First review the plan without `--apply`.** Nothing is written to the disk. A disk
holding the running Windows needs `--allow-system-disk`.

```
> partmove allocate 0 --from 5 --to 3 --size 20G --allow-system-disk
plan: take 20.00 GiB off #5, give to #3
  [ok] サイズ: 20480 MiB
  [ok] パーティション: #3 <- #5
  [ok] 移動するパーティション: #4, #5
  [ok] WinRE: the live WinRE partition moves; it is disabled first, re-enabled and verified after
  [ok] 縮小側のファイルシステム: #5: NTFS
  [ok] 拡張側のファイルシステム: #3: NTFS
  [ok] BitLocker: not present on moved partitions
  [ok] 実行中の Windows: not moved
  [ok] ページファイル: not on moved volumes
  [ok] 縮小可能な量: 25455.5 MiB available, 20480.0 MiB requested
  the donor can release at most 24.86 GiB
   1. reagentc /disable   (recovery partition #4 is the live WinRE)
   2. shrink #5: 162.38 GiB -> 142.38 GiB   (Resize-Partition)
   3. move #5 right 20.00 GiB   (journaled copy)
   4. move #4 right 20.00 GiB   (journaled copy)
   5. reagentc /setreimage + /enable    (recovery partition #4 at its new home; Winre.wim copied back first if /disable took it off)
   6. extend #3: 282.52 GiB -> 302.52 GiB   (Resize-Partition)
target disk 0: KIOXIA-EXCERIA SATA SSD (rev SBFA1b.1)
  serial  : ********K0W5
  size    : 480 GB  (480,103,981,056 bytes = 447.13 GiB)
  bus     : SATA
  ** this disk holds the running Windows **
  contents: GPT, 6 partitions
    #1   msr        128.0 MiB @     0.0 MiB
    #2   efi        100.0 MiB @   129.0 MiB  (no letter)
    #3   data      282.52 GiB @   229.0 MiB  C:\
    #4   recov       1.19 GiB @  282.74 GiB  (no letter)
    #5   data      162.38 GiB @  283.93 GiB  D:\
    #6   recov      846.0 MiB @  446.30 GiB  (no letter)
dry run: nothing written (add --apply)
```

**2. Run it with `--apply`.** After showing the same plan and disk information, it asks
for the last 4 characters of the serial number (`K0W5` in this example). In this example
it was started from a script, so `--yes` skips that. Progress goes to stderr (the `copy`
line updates in place; the values below are each step's last ones).

```
> partmove allocate 0 --from 5 --to 3 --size 20G --allow-system-disk --apply
  (plan and disk information same as 1.)
run log: C:\ProgramData\disk-manage\logs\partmove.log
step 1/6: reagentc /disable   (recovery partition #4 is the live WinRE) running
step 1/6: reagentc /disable   (recovery partition #4 is the live WinRE) done
step 2/6: shrink #5: 162.38 GiB -> 142.38 GiB   (Resize-Partition) running
step 2/6: shrink #5: 162.38 GiB -> 142.38 GiB   (Resize-Partition) done
step 3/6: move #5 right 20.00 GiB   (journaled copy) running
copy 100%  145793.0 MiB  87 MiB/s
step 3/6: move #5 right 20.00 GiB   (journaled copy) done
step 4/6: move #4 right 20.00 GiB   (journaled copy) running
copy 100%  1217.0 MiB  1 MiB/s
step 4/6: move #4 right 20.00 GiB   (journaled copy) done
step 5/6: reagentc /setreimage + /enable    (recovery partition #4 at its new home; Winre.wim copied back first if /disable took it off) running
step 5/6: reagentc /setreimage + /enable    (recovery partition #4 at its new home; Winre.wim copied back first if /disable took it off) done
step 6/6: extend #3: 282.52 GiB -> 302.52 GiB   (Resize-Partition) running
step 6/6: extend #3: 282.52 GiB -> 302.52 GiB   (Resize-Partition) done
done in 1712s
```

Moving D: (145,793 MiB of data in use) took most of the time, at about 87 MiB/s on a SATA
SSD.

**3. The result.** The run log (`%ProgramData%\disk-manage\logs\partmove.log`) keeps the
result at the end.

```
allocate disk 0: take 20.00 GiB from #5, give to #3
confirmed: --yes
2026-10-26T02:05:39Z result: ok (1712 s)
```

| | Before | After |
|---|---|---|
| C: | 282.52 GiB (36.1 GiB free) | **302.52 GiB** (56.1 GiB free) |
| D: | 162.38 GiB | 142.38 GiB (data unchanged) |
| Recovery partition | at 282.74 GiB | at 302.74 GiB. WinRE stays enabled |
| `Repair-Volume -Scan` | | NoErrorsFound on both C: and D: |

If it stops midway, `partmove resume --apply --allow-system-disk` (or the GUI's "Resume
interrupted work") continues from where it stopped. What to do when other operations or a
boot-time run stop is collected in [docs/recovery.en.md](docs/recovery.en.md).

## Getting it

[Releases](../../releases) has two forms.

- **Installer `disk-manage-vX.Y.Z-setup.exe`** (recommended): puts the three executables in
  `C:\Program Files\disk-manage` and makes Start menu shortcuts (optionally a desktop one).
  Uninstall from "Settings → Apps".
  - The install location is restricted to Program Files. The GUI runs with administrator
    rights and executes `partmove.exe` / `ssdclone.exe` from the same folder, so it must
    not live where a standard user can rewrite it.
  - While partmove / ssdclone is running, both installing (updating) and uninstalling are
    refused.
  - The run logs (`%ProgramData%\disk-manage\logs`) and journals survive an uninstall.
  - There is no code signing yet, so the first run shows a SmartScreen warning
    ([#8](../../issues/8)). Check your download against `SHA256SUMS.txt`.
- **Zip `disk-manage-vX.Y.Z-windows-x64.zip`** (portable): use the extracted three files
  while keeping them in the same folder.

Both are built with the static CRT and need no extra runtime (the WebView2 runtime ships
with Windows 10/11). Start `disk-manage-gui.exe` for the GUI (it asks for administrator
rights). Run the CLIs from a **terminal opened as administrator**.

### Checking for and installing a newer version (GUI; checking since v0.6.4, updating since v0.6.6)

Each time the GUI starts, it checks whether a newer version has been released.

- All it reads is the signed update manifest on the [latest release](../../releases/latest)
  (`release-manifest-v2.txt` and its signature `release-manifest-v2.sig`, about 1 KB together).
  It checks the signature (ECDSA P-256) against the public keys built into the GUI, and the
  product, repository, release number and expiry, before comparing versions. A manifest that
  fails any of these is ignored.
- When a newer version exists, "vX.Y.Z available" appears next to the version in the title
  bar. Clicking it opens the version dialog.
- **Update now** (only in a GUI installed with the installer) downloads and runs the installer,
  and only when you press it; nothing updates by itself. It goes like this:
  1. It refuses while an operation runs (including partmove / ssdclone started by another
     window or a scheduled backup), work is interrupted, a boot-time run (PreOS) is reserved,
     or another disk-manage window is open.
  2. It reads the update manifest again and checks its signature. A release number lower than
     one already seen, or the same number with different contents, is refused (the record is
     `update\trust-state.txt` in the install folder).
  3. It downloads the installer to `C:\Program Files\disk-manage\update\` and checks that its
     size and SHA-256 match the manifest and that its Authenticode signature, or the lack of
     one, matches what the manifest says (currently "unsigned"). From the check until it starts,
     the file is held open so it cannot be changed or deleted.
  4. It starts the installer with `/SILENT` (only a progress window shows) and the GUI closes.
     When the installation is done, the new GUI opens by itself.
  5. If it does not work out, the next time the GUI opens it says "Update did not finish" and
     shows where the installer's log is (`update\install.log`). The old version keeps running.
- A GUI that was not installed with the installer, such as the zip, cannot update itself: get
  the new version from the release page. v0.6.4 has no updater, so install v0.6.6 by hand.
- The requests go through Windows' WinHTTP and follow the system proxy settings and certificate
  store. They are plain HTTPS requests (User-Agent `disk-manage/<version>`), and downloads stay
  on github.com and its download hosts. The CLIs (partmove / ssdclone) make no network requests.
- To stop checking, click the version in the title bar and turn off "Check for a newer version
  at startup".

To build from source (Rust 1.85 or later, MSVC toolchain):

```
cargo build --release
```

Both tools only show the plan unless `--apply` is given; they do not write to the disk.

With `--apply`, right before writing it shows the target disk's model, serial number,
capacity, bus type and existing partitions, and asks for the **last 4 characters of the
serial number** (the capacity digits on a disk that does not report a serial). If it does
not match, it exits without writing anything. Disk numbers change when disks are
unplugged and reattached, so this confirmation catches a mistyped number. `--yes` skips
this confirmation (for test scripts). Where stdin is not an interactive console, `--apply`
without `--yes` is refused.

What an `--apply` run does (date/time, command line, source/target disk information,
plan, confirmation method, result) is recorded in the run log. Specify it with `--log
<file>`; the default is `%ProgramData%\disk-manage\logs\<tool name>.log`.

# partmove

The standard Windows features can only shrink a volume "from the end" and extend it "into
the space right after it". To extend C in a `C | recovery | D` layout:

1. Shrink D from its end with `diskpart`
2. Slide D → recovery to the right, in that order, with `partmove`
3. `extend` C with `diskpart`

```
partmove list <disk#>
partmove align-check <disk#>
partmove move <disk#> <partition#> (--to <offset> | --by <+/-size>) [--journal <file>] [--apply] [--allow-system-disk] [--yes] [--log <file>]
partmove resume [--journal <file>] [--apply] [--allow-system-disk] [--yes] [--log <file>]
partmove letter <disk#> <partition#> (--set <X> | --remove) [--apply] [--allow-system-disk] [--yes] [--log <file>]
partmove label <disk#> <partition#> <label> [--apply] [--allow-system-disk] [--yes] [--log <file>]
partmove set-type <disk#> <partition#> --type <data|recovery|esp|msr|GUID|0xHH> [--force-system] [--apply] [--allow-system-disk] [--yes] [--log <file>]
partmove set-attr <disk#> <partition#> [--hidden on|off] [--read-only on|off] [--no-automount on|off] [--active on|off] [--force-system] [--apply] [--allow-system-disk] [--yes] [--log <file>]
```

- Sizes are bytes or binary K/M/G/T, e.g. `--by 600M`
- Basic GPT disks only. MBR, dynamic disks and Storage Spaces are refused
  ([supported environments](#supported-environments)). Only `set-type` and
  `set-attr --active` also work on MBR disks
  (the "Drive letter, label, type, attributes" section)
- A disk holding Windows is refused without `--allow-system-disk`
- Put the journal on **a different disk than the one being moved** (e.g.
  `--journal X:\partmove.journal`)
- If it stops midway, `resume --apply` with the same `--journal`
- A volume being moved must be lockable (no open files). C: itself cannot be moved
- If the contents are NTFS, what gets copied is only the clusters the NTFS allocation
  map marks in use (plus the regions holding the boot sector at the front and the
  backup boot sector at the end). The allocation map is read from the on-disk `$Bitmap`
  of the quiescent volume after it is locked + dismounted. The bigger a low-usage
  partition is, the much faster this gets. When it is not NTFS, the bitmap cannot be
  read, the dirty flag is set, or it otherwise cannot tell, it copies everything as
  before (when in doubt it copies more).
  The total in the progress display is the number of bytes actually copied, so with a
  used-clusters-only copy it shows less than the partition length

## allocate (move space from D: to C:)

Packs the 3 steps above (shrink, slide, extend) into one command. While running on the
booted Windows, it hands D:'s free space to C::

```
partmove allocate <disk#> --from <part#> --to <part#> --size <n> [--journal <file>] [--apply] [--allow-system-disk] [--yes] [--log <file>] [--json]
```

- `--from` must be behind `--to`. With `C | recovery | D` that is `--from D --to C`, and
  the non-NTFS partitions in between (recovery, MSR and so on) are slid right
  automatically
- Existing free space in between is used first (each gap is rounded down to a 1 MiB
  unit). Each partition shifts right by "`--size` minus the total free space before it",
  so the shift differs per partition, and a partition fully covered by free space does
  not move at all. The donor also shrinks by only that difference, so when free space
  covers everything no shrink step is even emitted (the donor stays untouched)
- The order is (disable WinRE if needed) → (shrink `--from` if free space is not
  enough) → move the partitions that actually move to the right → extend `--to` →
  (re-enable WinRE if it was disabled). One journal manages the whole thing; wherever it
  crashes, `resume --apply` with the same `--journal` continues from that point. On
  resume it first checks every step's partition GUID against the current disk before
  doing anything, so a corrupted journal, or one of a different disk, is refused without running
  anything
- The donor's partition GUID is not changed by the move, so in a dual-boot setup where
  the donor holds another Windows, the BCD still points at it (the BCD identifies
  partitions by GUID)
- Pre-run checks: basic GPT; NTFS (the extend target, and the donor only when it will
  actually be shrunk); the moving partitions must not be BitLocker-encrypted (a donor or
  target that is only shrunk/extended is fine if unlocked. See "BitLocker / device
  encryption" below); the volumes that actually move must not hold a pagefile, a
  hibernation file or a swapfile; the target may be a system volume but must not be one
  of the moved partitions, and so on.
  The donor's shrinkable amount (`Get-PartitionSupportedSize`) is consulted only for
  the part the existing free space cannot cover. On a failure it reports the reason and
  refuses without touching anything. When the request exceeds this online lower bound,
  it diagnoses per volume what is stopping the shrink and lists it: a pagefile on that
  drive (with its in-use size), `hiberfil.sys` on the system drive (for hibernation and
  fast startup), and the storage of System Restore points (VSS shadow copies) placed on
  that volume, with its size. The GUI offers a remedy button per item (move the
  pagefile → restart, turn off hibernation, delete restore points — deleted restore
  points cannot be brought back). After a remedy, "Check again" re-measures the
  shrinkable amount. It does not identify which files remain (the "last unmovable
  file") — Windows has no reliable way to report it, so it lists only what it can and
  states "anything else cannot be identified". Offline processing that shrinks past the
  unmovable file is planned (issue #13)
- When the pagefile is on D:, move it to C: and restart first. The GUI shows why it
  stopped and the remedy, and its "Move the pagefile" → "Restart now" buttons do it as
  is. C: needs about as much room as the current pagefile (+ 2 GiB of margin); if it is
  short, the button is not shown and the change is refused. The restart happens 1 minute
  later and until then "Cancel restart" can stop it. With commands:

  ```
  partmove pagefile                          # show the pagefiles in use and configured
  partmove pagefile --off D: [--apply]       # take D: out of the configuration (if none is left, a system-managed one is made on C:)
  ```

  What changes is only the PagingFiles registry entry (the virtual memory setting);
  nothing is written to the disk. `--apply` needs a confirmation (`yes` input or
  `--yes`) and is recorded in the run log. It takes effect after a restart
  (until then the pre-check stops the run as "restart pending")
- When the hibernation file (`hiberfil.sys`) is holding the lower bound, disable
  hibernation to delete the file:

  ```
  partmove hibernate                           # show whether hiberfil.sys exists and its size
  partmove hibernate --off [--apply]           # delete it, disabling hibernation and fast startup
  ```

  Same effect as `powercfg /h off`, but done through Windows' public API
  (`CallNtPowerInformation`) without spawning a child process. Takes effect at once, no
  restart needed
- When restore point (shadow copy) storage is holding the lower bound, delete all shadow
  copies of that volume:

  ```
  partmove shadows                             # show the storage per volume
  partmove shadows --delete D: [--apply]       # delete every shadow copy stored on D:
  ```

  **Deleted restore points cannot be brought back** (both the command and the GUI button
  ask for confirmation). Done through the VSS management API, not `vssadmin`
- When a recovery partition (the live WinRE) is being moved, `reagentc /disable` runs
  first and it is re-enabled after the move. A WinRE installed by Windows Setup goes
  back to `C:\Windows\System32\Recovery` when disabled (`Winre.wim`) and the recovery
  partition is left empty, so the image is copied into its new location first, then
  `reagentc /setreimage` + `/enable` runs, the enabled state is verified, and only then
  is the copy under System32 deleted. If the recovery partition does not have enough
  free space it stops without changing anything
  (up to v0.3.2 this failed here with reagentc's message as shown on a Japanese Windows;
  in English it means "no valid image was found at the specified path". Install v0.3.3
  and `resume` (the GUI's "Resume") finishes the rest)
- `--json` prints the plan, each step and the progress machine-readably (the GUI uses
  it. [docs/json-protocol.md](docs/json-protocol.md))

## create / delete / format

Commands that create a partition in a GPT disk's free space, delete an existing
partition, or overwrite a filesystem (CLI only):

```
partmove create <disk#> --size <n> [--offset <o>] [--type data|esp|msr|recovery] [--fs ntfs|fat32|exfat|none] [--label <l>] [--letter <X>|--no-letter] [--apply] ...
partmove delete <disk#> <part#> [--force-system] [--apply] ...
partmove format <disk#> <part#> --fs ntfs|fat32|exfat [--label <l>] [--full] [--force-system] [--apply] ...
```

- Like the other commands, all three only show what they would write without `--apply`
  (dry run). `--apply` follows the destination serial confirmation and the run log
- `create`: without `--offset`, picks the frontmost free space that fits `--size`
  (rounded up to MiB). Position and length are always in 1 MiB units. `--type` is the
  GPT type, `--fs` defaults to NTFS (FAT32 for an ESP, none for an MSR). `--letter`
  gives a drive letter, `--no-letter` assigns none (also recorded in the GPT
  attributes). Anything other than a basic GPT disk (MBR, dynamic, Storage Spaces) is
  refused like everywhere else
- `delete`: a mounted volume is locked and dismounted first, then the GPT entry is
  removed
- `format`: formats the volume on the partition with FMIFS `FormatEx` (format.com and
  diskpart are not used). `--full` is a full format (the default is quick)
- `delete`/`format` refuse ESP, MSR and recovery partitions and partitions holding a
  pagefile or BitLocker without `--force-system`. However, **the partition of the
  running Windows itself and the ESP that Windows booted from are never touched, no
  matter the flag**
- These three end in a single partition-table write, so no journal is written (a crash
  is not a resume case, though the entry may remain)

## copy (copy a partition)

A command that clones one partition into free space on another GPT disk (CLI only). It
uses the same copy mechanism as `ssdclone` (NTFS is read from a VSS snapshot, used
clusters only; anything else is a raw copy. Every copied range is read back and
verified):

```
partmove copy <src-disk#> <part#> <dst-disk#> [--offset <o>] [--size <n>] [--letter <X>] [--no-vss] [--no-verify] [--strict-writers] [--apply] ...
```

- Placed like `create`: without `--offset` it picks the frontmost free space that fits.
  `--size` defaults to the source's size; a `--size` larger than the source makes the
  partition bigger, and on NTFS the filesystem is also extended to the new size after
  the copy (the same `Resize-Partition` as `resize`). A smaller `--size` is refused
- The new partition gets a **new unique GUID** (the original GUID is not copied. It is
  on another disk, so the NTFS volume serial does stay identical — Windows tolerates a
  duplicate on a different disk. Same handling as `ssdclone`). The type and attributes
  stay as the source's. A drive letter is assigned only when `--letter` is given
  (otherwise the "do not assign a letter" attribute is set)
- Refuses when: the source is BitLocker (`-FVE-FS-`), source disk = destination disk,
  the destination is not a basic GPT disk (MBR, dynamic, Storage Spaces), the two have
  different logical sector sizes, or the destination is the running Windows' disk
  (can be lifted with `--allow-system-disk`)
- Crash safety: **the GPT entry is written only after the data copy and verification
  are done**. If it stops midway, Windows cannot see a half-made partition and only
  mid-copy data is left in unallocated space, so just run the same command again (no
  journal is written. If it stops after the entry was written, the copy itself is
  complete — only the NTFS extend for a larger `--size` may not have run yet; run
  `Resize-Partition` later in that case)
- `--no-vss` / `--no-verify` / `--strict-writers` mean the same as on `ssdclone`
  (read a live NTFS without a snapshot / do not read back and verify / abort when a
  VSS writer fails)

## backup / restore / image-info (back up to an image and restore)

Saves only the **used clusters** of one NTFS partition into an image file in its own
format, and restores it somewhere else later. On the CLI these are the three commands
below; in the GUI, "Back up…" in a partition's action menu (pick destination,
compression and incremental base → review → confirm → run) and "Restore from image" in
the left nav (show an image's contents and `--verify` it → pick create-new or
overwrite an existing partition → review → confirm → run) do the same thing.
Adding `--base` makes the backup incremental:

```
partmove backup <disk#> <part#> --to <image-file> [--compress] [--base <earlier-image>] [--apply] [--yes] ...
partmove restore <image-file> <disk#> [--part <n> | --new] [--size <bytes>] [--base <image>] [--apply] [--yes] ...
partmove image-info <image-file> [--verify] [--base <image>] [--json]
```

- **backup**: a mounted NTFS is read from a VSS snapshot (the running C: can be one
  too), an unmounted NTFS has its $Bitmap read directly, and only the used clusters go
  into the image. Things a snapshot cannot freeze — pagefile, hibernation file, the
  VSS diff area and so on — are excluded the same way as in ssdclone and named in the
  plan
- Image format (version 2): a 128-byte header (magic, version, source disk/partition
  GUIDs, type GUID, attributes, partition length, sector size, NTFS geometry) + a
  128-byte second header (image id, the base's id and SHA-256 trailer, block size,
  block count, the base's file name, creation time) + base name + extent table
  (offset, length, stored length per used range) + the data body (`--compress` is
  deflate in 1 MiB units) + a per-block used map and SHA-256 map + a whole-image
  SHA-256 at the end. It is written to `<file>.tmp`, re-read and verified, and only
  then renamed to the real name. Version 1 images from the first stage read as they
  are
- **Incremental backup**: `backup --base <existing image>` stores only the used blocks
  (fixed size aligned to cluster boundaries, normally 1 MiB) whose contents changed or
  that newly came into use. Since each image carries a per-block SHA-256 map, the next
  incremental can compare against the map without reading the base's data (the base is
  read only, never written). Blocks no longer in use are expressed in the map (a
  restore does not write them). A base that is not an image of the same partition is
  refused (mismatching disk/partition GUIDs, partition length, sector size or NTFS
  geometry). Keep all files through the full image available. The output cannot replace
  the base or any ancestor. An existing file with the additional suffix `.tmp`
  also stops the backup. A version 1 full
  image can also be the base (its stored data is read and the map recomputed)
- Refuses when: not NTFS, BitLocker, MOVING, the output is on the partition being
  imaged, the destination volume's free space is short of the estimate, `--base` is a
  different partition or a different geometry
- **restore**: the image's SHA-256 and extent table are fully verified first, and if
  it is damaged it refuses without writing a single byte to the target. Given an
  incremental image it walks the chain: it looks for the base file name recorded in
  each image in the same folder (only the tip's base can also be given explicitly with
  `--base`). Before it starts writing it verifies the whole chain (each file's
  trailer, the id links, that the source partition matches), and refuses without
  writing anything if even one member is missing, damaged or mismatched. Each block
  comes from the newest image in the chain.
  `--new` restores as a new partition in free space (like copy, "read back and verify
  the written data, then publish the GPT entry", so a stopped run leaves no half-made
  partition visible). `--part <n>` overwrites an existing partition of the same or
  larger size, with the same protection rules and confirmation as delete/format; the
  GPT entry stays as it is (the volume is locked and dismounted before writing)
- `image-info`: shows the header (`--json` for machine-readable). For an incremental
  it shows the chain's composition (each image's kind, time, block count, size) oldest
  first. `--verify` reads back the table, the data body and the SHA-256 trailer and
  compares them (read-only, the disk is not touched)
- The restored partition GUID is new by default. `--keep-guids` uses the image's GUIDs
  as they are, but refuses if the same GUID exists on a connected disk
- `--size` can make the restore destination larger than the image (smaller is
  refused). On a larger destination NTFS is extended: `--new` publishes at the image's
  length and then `Resize-Partition`s; `--part` extends after writing is done and the
  volume is remounted, via `FSCTL_EXTEND_VOLUME` (the same thing as diskpart's
  `extend filesystem`)

### schedule (scheduled backups)

The command set that leaves `backup` to Task Scheduler. The definition lives at
`%ProgramData%\disk-manage\schedules\<name>.txt` (machine-readable text with
`kind=schedule`, written as `.tmp` + a durable rename); the task is registered as
`\disk-manage\backup-<name>` and runs `schedule run <name> --apply --yes` as SYSTEM:

```
partmove schedule add <disk#> <part#> --dir <folder> --every daily|weekly:<mon,tue,...> --at HH:MM [--full-every N] [--keep-chains K] [--compress] [--name <id>] [--apply] [--yes] ...
partmove schedule list [--json]
partmove schedule remove <name> [--apply] [--yes]
partmove schedule run <name> [--apply] [--yes] [--log <file>]
```

- `--every daily` is every day, `weekly:<mon,tue,...>` once a week on the given
  weekdays, `--at` the local time HH:MM. `--full-every N` (default 7) makes the next
  run a full once the chain reaches N images; `--keep-chains K` (default 2) is how
  many chains to keep
- `schedule run` decides full vs incremental itself: no chain, chain length at or over
  `--full-every`, a broken link or a missing member, or a changed partition geometry
  all mean a full; otherwise an incremental based on the chain tip. A dry run shows
  the kind, the base, the output file name and the chains that retention would delete
- The source is resolved by **disk/partition GUIDs, not disk numbers** (numbers change
  when disks are unplugged and reattached). If it cannot resolve to exactly one it
  fails (removed, forgotten to attach, multiple hits with the same GUID)
- `add` runs the same pre-checks as `backup` (is it NTFS, not MOVING, not BitLocker,
  is the destination not on the source partition itself) and will not register a
  definition that would fail every run. The destination's free space is checked on
  each run
- Pass a folder that does not exist to `--dir` and `add` creates it restricted to
  SYSTEM/Administrators (the parent folder must exist). An existing folder can be
  used under conditions (see "Security" below)
- Retention is **per chain**: it only runs after a new full has verified and been
  published, keeps the `--keep-chains` newest chains (including this run's) and
  deletes older chains whole. The delete order is from a chain's tip toward its full —
  if it stops midway, what remains is a restorable leading part. Because deletion
  happens after the new full, the destination transiently needs **keep + 1 chains
  worth** of room (`run`'s capacity estimate is usage-based — a mounted NTFS uses the
  live bitmap and unstable files, an unmounted one the raw $Bitmap)
- Only files that are directly under `--dir`, strictly named
  `<name>-YYYYMMDD-HHMMSS-full|incr.pmimg`, and whose header matches the definition's
  disk/partition GUIDs are eligible. Another definition sharing a prefix
  (`data-nightly-*` against `data`, say), unrelated files and broken images are
  **never touched**
- The last result is written to `schedules\<name>.last.txt` (status, start/finish,
  kind, file, bytes, deleted files, error). `schedule list` shows it, and `--json`
  emits it as the `last` object. A failure exits non-zero so Task Scheduler keeps the
  result
- Security (mandatory because it runs as SYSTEM; everything fails closed):
  - `add` applies the protected DACL to the three folders
    `%ProgramData%\disk-manage`, `schedules` and `logs` — only SYSTEM and
    Administrators have full control, nothing is inherited.
    The definition, the task XML, last.txt, the lock and the run log are CREATE_NEW'd
    with an explicit descriptor of "owner BUILTIN\Administrators +
    SYSTEM/Administrators-only DACL" from the moment they are created (they never
    inherit a pre-existing file's DACL). On hosts with UAC off or the "object creator"
    policy, files an administrator creates are owned by the user SID, so the
    descriptor is attached at creation time.
    `add` also re-aligns an existing `logs\partmove.log` to the same owner/DACL
    (reparse-pointed or hard-linked ones are refused)
  - `run` proves the trust chain **before** opening the definition:
    `%ProgramData%\disk-manage` → `schedules` → `logs` → `partmove.log` → the
    definition file, each checked for "not a reparse point" + "owner is SY or BA" +
    "no ACE gives write-capable rights to any other SID (non-allow/deny ACE types are
    refused too)"; the log additionally requires the hard link count to be 1 — if a
    regular user could rewrite the definition or the log, they could make SYSTEM
    image any partition to a location they can read. last.txt is re-checked for
    reparse points right before writing and is not written if it was swapped.
    Every file is created with FILE_FLAG_OPEN_REPARSE_POINT, so SYSTEM cannot be made
    to create a file where a planted symbolic link points
  - The exe the task runs is the normalized path of the running partmove.exe, and
    `add` refuses unless it is under `%ProgramFiles%` (ProgramW6432) — an exe a user
    can rewrite must not run as SYSTEM
  - A scheduled image can hold administrator-only content, so it is born with a
    SYSTEM/Administrators-only DACL (the folder may be readable but not the image).
    On a volume that cannot hold ACLs (FAT/exFAT etc.) `add` warns (anyone who can
    open the drive can read, write and delete the image) and `run` continues without
    a DACL
  - The destination folder must not be swapped out either. `run` writes there as
    SYSTEM and deletes old chains. If a regular user can rename any one of the
    destination or the folders above it (up to the drive root), they can swap in a
    junction and have a C: image (SAM hive included) written to their own USB stick.
    Under the default ACLs, a folder made at a drive root can be modified by
    Authenticated Users. Therefore:
    - `add` makes a not-yet-existing folder restricted to SYSTEM/Administrators from
      creation. An existing folder is accepted only when only
      SYSTEM/Administrators can change it and its parent folders. An existing
      folder's DACL is never rewritten (its contents' ownership is unknown)
    - Junctions and mounted folders cannot be used as the destination or anywhere
      along its path
    - `run` re-proves this chain every time, on handles opened without following
      links
    - Only files whose owner and DACL meet the same conditions as a scheduled image
      count as candidates at the destination. It never makes someone's planted valid
      image a base, nor deletes one through retention
    - It also proves every time that the destination is still on the volume `add`
      verified: while a removable destination is away, a regular user can give the
      same drive letter to their own USB stick (with FAT there is no ACL to check,
      and on NTFS they can prepare a folder identical to the one `add` made):
      - `add` records the destination's volume (`\\?\Volume{GUID}`) in the
        definition, and `run` fails without writing anything unless the drive letter
        points at that volume
      - A volume GUID is not a secret (`mountvol` shows it to anyone, and a
        byte-level copy of the volume keeps the same GUID). So `add` also leaves a
        key file of 32 random bytes readable only by SYSTEM/Administrators at the
        destination (`<name>.dest-key`), and records its SHA-256 in the definition.
        `run` writes only when the key matches. Anyone who is not an administrator
        of this PC cannot read the key, so they cannot copy it to a crafted USB
        stick
      - Between the checks and the first image bytes, making the snapshot or an
        incremental's hash pass can take minutes. So right after the `.tmp` is
        created, before a single byte is written, the volume the file's handle
        points at, the drive letter and the key are proved again. Swapping after
        that only fails the write: the open handle keeps pointing at the removed
        volume, and nothing lands on other media
      - If you swap the destination disk, `schedule remove` and then `add` again
      - A removable destination assumes the media itself is under your control.
        Anyone who can walk away with the media can read both the image and the key
        on another PC (the ACL only works on this PC)
- `schedule remove` deletes only the task and the definition. It never deletes image
  files (the key file at the destination stays too. `add` with the same name replaces
  it)
- In the GUI, "Scheduled backups" in the left nav lists, runs now and removes, and
  "Schedule…" in a partition's action bar registers (the GUI does the confirmation and
  runs `--apply` with `--yes`. The same pre-checks and destination trust chain as the
  CLI apply as they are)

## split / merge (splitting and merging partitions)

Commands that split or join an NTFS data partition **folder by folder** (CLI only).
Both run while Windows stays up, and each file is moved in the order "copy → read back
and SHA-256 compare → rename to the final name → delete the source":

```
partmove split <disk#> <part#> --dir <folder> [--dir <folder>]... [--label <L>] [--letter <X> | --no-letter] [--apply] ...
partmove merge <disk#> <A#> <B#> [--apply] ...
```

- **split**: shrinks the back of the partition, makes a new partition there, and moves
  the `--dir` folders into it (drive-letter form like `D:\Photos`, or a relative path
  from the root like `Photos`). The new partition's size is the moved files' actual
  size (rounded up to clusters + MFT estimate + 64 MiB) plus 10% headroom (at least
  1 GiB). The label defaults to the first folder name, the drive letter to the first
  free one (D: onward)
- **merge**: moves B's files (B is right after A, with only free space between) into
  `A:\_merged_<B's label>`, deletes B and extends A to B's end (on a name clash `_2`,
  `_3`…). B gets the same protections as `delete` (the running Windows, ESP,
  pagefile, BitLocker and so on). A may be C:
- Junctions and symbolic links move as links (the link target is not followed).
  Alternate data streams, ACLs, attributes, timestamps and compression move along too
- Refuses when: a file to move is in use (a list is shown, so close it and rerun), a
  file kind not supported yet (EFS-encrypted, hard links, cloud placeholders and so
  on), not NTFS, splitting the running Windows' partition, A's free space short of
  B's files, or the partition cannot be shrunk by the amount the new partition needs
  (Windows' shrink limit)
- Crash safety: the steps (shrink, create, move per folder, delete, extend) are
  recorded in one journal and `partmove resume` continues from there. At whatever
  point it stops, each file stays **whole on at least one side** (a mid-copy file is
  named `.dm-partial` and does not get its final name until it verifies; the source is
  deleted only after the verify). On resume, a file present under the same name on
  both sides is compared by content and the source is deleted only if they match (if
  they differ, it stops without deleting anything). While stopped mid-move the folder
  shows split across both volumes

### `merge --preos`: merge a B that has files in use at boot time

```
partmove merge <disk#> <A#> <B#> --preos [--apply] [--yes]
```

When B's files are open by an app or a service and cannot be moved, this reserves the
merge for the PreOS (boot-time run) at the next restart. Reserving, checking and
cancelling work the same as `move --preos` (`preos --status` / `--cancel` /
`--rearm`).

- At reservation: files refused only for being "in use" are passed as a listed
  warning. EFS, hard links, unsupported reparse points and so on are refused as
  before. The hibernation check is the same as `move --preos`
- In PreOS: the queue is the 3 steps "move files → delete B → extend A"
  - Before moving files it scans B once more; if even one file cannot be moved or A's
    free space is short, it fails without moving a single file (for example when
    files were added after the reservation)
  - The move works the same as online (per file: copy → SHA-256 verify → final name →
    delete source). If the power goes off midway, the next PreOS boot continues from
    there
  - Deleting B is refused if anything but `System Volume Information` /
    `$RECYCLE.BIN` is left on B. If it stops before the deletion is recorded but B is
    gone and no other partition is in its range, it counts as done
  - Extending A is the same as `allocate --preos` (rewrite the GPT length, then
    `FSCTL_EXTEND_VOLUME`)
- Limitation: between the reservation and the restart, do not create a `_merged_…`
  folder of the same name on A (contents would mix)

### `split --preos`: split off folders that are in use or on C: at boot time

```
partmove split <disk#> <part#> --dir <folder> [--dir <folder>]... [--label <L>] [--letter <X> | --no-letter] --preos [--apply] [--yes]
```

When a folder to move has files in use, or you want to split a folder off the running
Windows (C:), this reserves the split for the PreOS at the next restart. Checking and
cancelling work the same as `move --preos`.

- At reservation: while the host stays online, it shrinks P and creates Q (format,
  drive letter), writes the queue (shrink and create done, only the file moves
  pending) and reserves the next boot. Files refused only for being "in use" pass as
  a listed warning like `merge --preos`, and the hibernation check is the same.
  Because the reservation is recorded in the usual split journal, a stop midway can
  be redone with `partmove resume` (the queue is not made twice)
- Folders on C: can be given to `--dir` too, but folders Windows needs to boot and
  maintain itself are refused (Windows, Program Files, ProgramData, Recovery, the
  Users container, each profile's root and AppData, known-folder roots and so on).
  Your own folders and folders inside the known folders can be moved
- In PreOS: the queue executes only the file move. Before moving it scans the folders
  once more; if even one file cannot be moved or the destination's free space is
  short, it fails without moving a single file (for example when files were added
  after the reservation)
- Limitation: between the reservation and the restart, do not create a folder of the
  same name on Q (visible with a drive letter; contents would mix)

## recluster (change an NTFS cluster size)

A command that changes an NTFS partition's cluster size without losing its contents
(CLI only):

```
partmove recluster <disk#> <part#> --cluster <bytes> --stage <X:\dir> [--apply] [--yes] ...
```

`--cluster` is a power of two from 512 B to 64 KiB (e.g. `4096`, `65536`). The
procedure is 3 steps:

Use a dedicated empty or new staging folder. After an interruption, leave the files and
tracking information intact and resume with the original journal. Finish staged operations
started in v0.6.4 or earlier with the original version before upgrading.

1. **stage**: moves every file of the volume to `--stage` (a folder on another NTFS
   volume), one file at a time in the same "copy → SHA-256 verify → final name →
   delete source" order as split/merge
2. **format**: quick-formats the volume at the given cluster size. GPT entry, volume
   label and drive letters stay as they are
3. **restore**: moves the staging folder's contents back and deletes the emptied
   staging folder

- `--stage` must be on NTFS **on another volume** (to preserve alternate data
  streams, ACLs and junctions). Its free space must be at least the moved files'
  actual size (rounded up to clusters + MFT estimate). The volume's root itself
  cannot be given
- Right before the format, the staging folder's file and byte counts are re-checked
  against the journal's record, and if they disagree it does not format. The staging
  folder is deleted only after everything is moved back, so wherever it stops every
  file stays whole on one side or the other
- If it crashes midway, `partmove resume --apply` continues from there (the journal
  is `kind=recluster`)
- Refuses when: not NTFS or no volume; the same cluster size as now; an invalid size;
  `--stage` on the target's own volume, not NTFS, short of free space or a drive
  root; files in use, EFS, hard links, unsupported reparse points (the same scan as
  split/merge); the running Windows' partition, ESP, MSR, recovery, pagefile,
  BitLocker (the protection matrix is the same as delete/format; what `--force-system`
  relaxes is relaxed the same way)
- The journal file cannot be placed inside the target partition or the staging folder
  (they are lost to the format or the delete, so it is refused)

## Drive letter, label, type, attributes (letter / label / set-type / set-attr / align-check)

Small write commands that change a partition's "surrounding information" rather than
its contents. letter / label / align-check are GPT-disk only (MBR is refused, same as
move); `set-type` and `set-attr --active` also work on MBR disks. The dry run →
`--apply` (confirmation + run log) flow is the same as move.

```
partmove letter <disk#> <partition#> (--set X | --remove)
partmove label <disk#> <partition#> <label>
partmove set-type <disk#> <partition#> --type <data|recovery|esp|msr|GUID|0xHH>
partmove set-attr <disk#> <partition#> [--hidden on|off] [--read-only on|off] [--no-automount on|off] [--active on|off]
partmove align-check <disk#>
```

- `letter`: assigns or removes drive letters with `SetVolumeMountPointW` /
  `DeleteVolumeMountPointW`. `--set X` makes X the volume's only letter (a volume can
  only hold one letter, so the current letter is removed first and then X assigned; if
  X cannot be assigned it goes back to the original letter). `--remove` takes all
  letters off. **The running Windows' drive letter (C: and so on) and the letter of a
  drive holding a pagefile can be removed by neither `--set` nor `--remove`**
- `label`: changes the volume label with `SetVolumeLabelW` (empty string clears it).
  NTFS allows 32 characters, the FAT family 11 (no DOS reserved characters, no
  non-ASCII). A label exceeding that filesystem's rules is refused
- `set-type`: on a GPT disk, changes the partition type GUID in a single layout write
  (the same write path move uses, with a read-back check). A name —
  `data`/`recovery`/`esp`/`msr` — or any GUID. It cannot be changed to the dedicated
  GUID of a partition being moved (`MOVING`). **ESP / MSR / a recovery partition on
  the system disk need `--force-system`, and the running Windows' own partition is
  never changed, even with `--force-system`**.
  On an MBR disk it rewrites the type byte (a primary's at LBA 0, a logical's in its
  own EBR's one sector): a hex byte such as `0x07` (NTFS/exFAT), `0x0B`/`0x0C`
  (FAT32), `0x06`/`0x0E` (FAT16), `0x83` (Linux), or an alias — `data` (0x07) /
  `recovery` (0x27) / `esp` (0xEF). Empty (0x00), extended (0x05/0x0F/0x85) and
  dynamic (0x42) types, a type change of the extended container itself (it breaks the
  EBR chain), a protective MBR and a broken signature are refused
- `set-attr`: changes GPT attribute bits — `--hidden` (bit 62, keep it out of
  Explorer), `--read-only` (bit 60, make the volume read-only), `--no-automount` (bit
  63, do not assign drive letters automatically). Multiple flags allowed. Unrelated
  bits stay as they are, so a recovery partition's `0x8000000000000001` is not
  broken. The protection rules are the same as set-type.
  On an MBR disk only `--active on|off` is usable (GPT bits are refused on MBR, and
  `--active` on GPT is refused too). Following the BIOS rule, `--active on` states in
  the plan that it clears the other primaries' active flags on the same disk, and
  writes LBA 0 exactly once. It cannot be set on logical partitions or the extended
  container, and **on the disk Windows is on it is refused even with
  `--allow-system-disk`** (a wrong active flag makes the machine unbootable). For
  either MBR command, the disk signature, every partition's position and length, and
  the EBR chain are compared before and after the write, and the written sector is
  read back for a match
- `align-check`: a read-only command that shows how far each partition's start is off
  a 1 MiB (and 4 KiB) boundary. When one is off, it shows the `partmove move` command
  that would slide it into place, as far as the neighbouring free space allows (it
  does not move it by itself)
- `list`'s display was also enriched: it additionally shows drive
  letters, filesystem, label, used/free space, attribute names (e.g.
  `attrs:required,no_automount`) and BitLocker, as far as Windows can answer

## resize (shrink / extend a partition)

A command that shrinks or extends one NTFS partition in place (CLI only). The
filesystem and the GPT entry are changed together by Windows' `Resize-Partition`
(the same mechanism as `allocate`'s shrink and extend steps):

```
partmove resize <disk#> <part#> (--size <n> | --by <+n|-n>) [--force-system] [--apply] ...
```

- `--size` is the new size, `--by` the change (`+` extends, `-` shrinks). Sizes are
  always in 1 MiB units
- Shrink: it refuses to go below the lower bound `Get-PartitionSupportedSize`
  reports (due to unmovable files). When the request is under that online bound, the
  same diagnosis as `allocate` lists what cannot move (pagefile, hiberfil.sys,
  restore-point storage) with sizes, and points at the remedies (the
  `partmove hibernate --off` / `partmove shadows --delete` / `pagefile --off` +
  restart above). Rerunning after a remedy re-measures the bound
- Extend: it only extends into free space immediately after the partition. When a
  different partition sits right after it, it refuses and points at
  `partmove allocate` (moving space from a partition further back). The filesystem
  grows to fill the new partition size
- A dry run shows the current size, the lower bound, the upper bound (the free space
  right after) and the plan. `--apply` is the usual serial confirmation + run log
- The target is a partition holding an NTFS volume (basic or recovery type).
  Recovery partitions are in practice refused, though, because Windows
  (`Get-PartitionSupportedSize`) neither shrinks nor extends them. ESP/MSR and other
  filesystems are refused. A BitLocker volume can be shrunk/extended still encrypted
  when unlocked (refused while locked or mid encryption/decryption; `--force-system`
  downgrades it to a warning). The running Windows' partition (C:) can also be
  shrunk/extended online as far as Windows allows, with `--allow-system-disk`
  (extending C: works directly as the finishing step after `allocate` or
  `ssdclone --grow-c`)
- A volume being shrunk is also refused when it holds another Windows' hibernation
  image (a shrink moves filesystem data, so the hibernated Windows would break on
  resume)
- "Take space from Y and grow X" is `allocate`, not `resize`
- It finishes in a single `Resize-Partition`, so no journal is written. After
  `--apply` the GPT length is read back and checked

## convert (MBR ⇔ GPT conversion)

Switches a data disk's partition style between MBR and GPT without erasing its
contents (CLI only). diskpart's `convert gpt`/`convert mbr` only accept an empty
disk, and `mbr2gpt` is for system disks with strict conditions, so this covers the
data disks those do not:

```
partmove convert <disk#> --to gpt|mbr [--allow-system-disk] [--apply] [--yes] [--log <file>] [--json]
```

- Every partition's position, length and contents stay byte-identical. Only the
  partition-table areas are rewritten
- **MBR → GPT**: on top of the primary partitions, it also reads the logical
  partitions inside the extended partition (the EBR chain) and makes them parallel
  GPT entries at the same positions (the extended shell goes away). Type byte
  mapping: `0x07` (NTFS/exFAT), `0x0B`/`0x0C` (FAT32) → basic data, `0x27` →
  recovery, `0xEF` → ESP. Any other type is refused, naming the byte.
  Because GPT uses the first 34 sectors (6 on 4Kn) and the last 33 (5 on 4Kn), a
  disk with a partition or an EBR overlapping them is refused. In that case a
  `partmove move` can slide it first and the conversion then works (it shows the
  needed distance and the command; it does not move it by itself)
- **GPT → MBR**: at most 4 partitions (no logical-partition synthesis). A partition
  whose end is past the MBR limit (2^32 − 1 sectors ≒ 2 TiB at 512 B) or whose GPT
  type has no MBR counterpart is refused. An MSR is dropped only when its contents
  are not a filesystem, with "will be deleted" stated in the plan (MBR has no MSR)
- **Normally the target is a data disk**. A disk containing a partition with the
  MBR active (boot) flag or an ESP in use is refused (see the system-disk path
  below)
- **Converting the system disk MBR → GPT** (with `--allow-system-disk`, CLI only,
  experimental). The conversion itself is delegated to Windows' own
  `%windir%\System32\mbr2gpt.exe`; partmove handles the pre-checks, confirmation,
  run log, post-verification and the guidance for the next steps (see "Converting
  the system disk to UEFI" below). The GPT → MBR direction is refused because
  Windows 11 assumes UEFI and there is no standard way to write BIOS boot code
- The write order is crash-safe: MBR → GPT writes the backup GPT at the end → the
  primary GPT at the front → and lastly rewrites LBA 0 into a protective MBR; GPT →
  MBR does the reverse, writing the real MBR at LBA 0 first and then wiping the GPT
  remnants. No matter which single-sector write a crash lands in, the disk reads as
  one of the two formats. There is no journal; if it stops, **running the same
  `partmove convert` again finishes the rest** (the disk itself is the record)
- After the conversion, `IOCTL_DISK_UPDATE_PROPERTIES` makes Windows re-read it, and
  the format, each partition's position and type are checked against the plan
  before it completes
- Because the volume IDs change, drive letters can change. A BitLocker volume's
  contents carry over as they are, but a warning is shown at plan time

### Converting the system disk to UEFI (MBR → GPT)

Converts the disk the running Windows is on from MBR to GPT so it can switch to UEFI
booting (CLI only, experimental). The conversion itself is delegated to Windows' own
`%windir%\System32\mbr2gpt.exe`; partmove only takes care of the pre-checks,
confirmation, run log, post-verification and the guidance for the next steps:

```
partmove convert <disk#> --to gpt --allow-system-disk [--apply] [--yes] [--log <file>] [--json]
```

- The target is **only the MBR disk the running Windows is on**. Passing
  `--allow-system-disk` for a data disk is refused as well. `--to mbr` is always refused (Windows 11
  assumes UEFI/GPT and there is no standard way to write BIOS boot code). If it is
  already GPT it ends as "no conversion needed"
- Pre-checks (its own MBR parse + host information; anything unknown counts as a
  failure): at most 3 primary partitions, no extended/logical, exactly one active,
  the GPT areas (first 34 / last 33 sectors) free, type bytes in Windows'
  mapping table (0x07/0x0B/0x0C → basic data, 0x27 → recovery), the running
  firmware is BIOS, the OS partition can be shrunk for the ESP (100 MiB on 512e,
  260 MiB + margin on 4Kn), the BCD's default entry points at the running Windows,
  BitLocker is decrypted or protection-suspended (volumes with protection enabled,
  mid-encryption or locked are refused; it guides the suspension —
  `Suspend-BitLocker -RebootCount 0`), no PreOS reservation, `mbr2gpt.exe`
  present. Fast startup enabled and the need to switch firmware are warnings
- **Even on a dry run** it runs `mbr2gpt /validate /disk:N /allowFullOS
  /logs:<temp folder>` and puts the exit code and the log tail into the checks
  (validate writes nothing)
- `--apply` is the usual confirmation gate (target identity + typed confirmation,
  with "UEFI boot only from now on" stated on the plan line) + run log. It runs
  `mbr2gpt /convert` and records the exit code (0 success / … / 100 = GPT
  conversion succeeded but part of the BCD was not restored) and the output
- On success it re-reads with `IOCTL_DISK_UPDATE_PROPERTIES` and verifies: it is
  now GPT; every partition's start is unchanged; only the OS partition shrank by
  the ESP amount; exactly one ESP appeared, inside the old OS range and overlapping
  nothing; the 0x27 kept its recovery type + attributes; the old system partition
  became basic data
- Even on a failure exit code it re-reads the layout and shows the real state —
  "still MBR (BIOS boot as before)" or "it did become GPT" — and where the log is
- Guidance after success: full shutdown (`shutdown /r /t 0`, or with fast startup
  enabled `powercfg /h off` then `shutdown /s /t 0`) → switch the firmware to UEFI
  boot → if BitLocker was suspended, delete and recreate the protectors and resume
  it. The old system partition (now basic data, possibly assigned a drive letter on
  the first UEFI boot) can have its letter removed with `partmove letter <disk>
  <part#> --remove --apply --allow-system-disk` (the number is the one in the
  post-conversion GPT, and the guidance shows that number). **It never changes the
  firmware or any BCD or registry setting by itself**

## wipe / recover (erasing, recovering deleted partitions)

`wipe` fills a partition or a whole disk with zeros to erase the data, and `recover`
finds a deleted partition inside free space and writes its GPT entry back (CLI
only):

```
partmove wipe <disk#> [<part#>] [--trim] [--verify] [--force-system] [--apply] ...
partmove recover <disk#> [--deep] [--apply --pick <n>] ...
```

- `wipe`: with a partition number it zero-fills only that partition's byte range
  (the GPT entry stays). Without one it wipes the whole disk — the partition table
  goes too. `--apply` is the usual serial confirmation + run log
- The refusal rules for a partition wipe are the same as `delete`/`format` (ESP,
  MSR, recovery, BitLocker are lifted with `--force-system`. The running Windows'
  partition and its ESP are never touched no matter the flag). **A whole-disk wipe
  is refused on the running Windows' disk under every flag** — it erases the OS
  itself, so neither `--allow-system-disk` nor `--force-system` helps
- With either wipe, a volume overlapping the range is locked and dismounted first
  and held that way to the end (a volume that cannot be locked because it is in
  use — one holding a pagefile, for example — is refused before writing)
- `--verify`: reads back the wiped range sector by sector and checks it is zeros
- `--trim`: after the zero-fill, only when the device answers TRIM support via
  `StorageDeviceTrimProperty`, it issues DSM TRIM
  (`IOCTL_STORAGE_MANAGE_DATA_SET_ATTRIBUTES`' `DeviceDsmAction_Trim`) over the
  range. Unsupported or failed is only reported; the wipe itself still counts as
  successful (the zero-fill is the substance)
- A crash mid-wipe cannot break the partition table: a partition wipe writes only
  inside its own range, and a whole-disk wipe writes front to back so the table is
  the first thing gone. No journal is written (it is idempotent; just rerun)
- `recover`: a read-only scan that looks for deleted partitions (it never reads
  inside existing partitions). It looks for NTFS (including ones found via the
  backup boot sector at the end), FAT32 and exFAT boot sectors, first only on 1 MiB
  boundaries; `--deep` checks every sector of the free space. Candidates whose BPB
  checks out, whose NTFS backup boot sector matches and whose $MFT/$MFTMirr record
  signatures hold are shown with `high` confidence, the rest `low`, together with
  the label, position and size it could read
- `recover --apply --pick <n>`: writes the chosen candidate back as a GPT basic
  data partition (with a new unique GUID). A candidate overlapping an existing
  partition is always refused. Without `--apply` nothing is written
- Erasure via ATA Secure Erase / NVMe Format is **not implemented**: over a USB
  bridge it mostly cannot reach the device (bridges do not pass through ATA/NVMe
  passthrough, or swallow it), a device in frozen state refuses the command itself,
  and a mistake can brick the drive. Zero-fill + TRIM, which can overwrite every
  sector for sure, is this tool's safe choice (Secure Erase would go through the
  SECURITY SEND/RECEIVE family `IOCTL_ATA_PASS_THROUGH`, NVMe Format through
  `IOCTL_STORAGE_PROTOCOL_COMMAND`)

## check (filesystem check, repair, surface test)

`check` runs chkdsk against a partition's volume (CLI only):

```
partmove check <disk#> <part#> [--surface] [--repair] [--allow-system-disk] [--apply] [--yes] [--json] [--log <file>]
```

- The default is **read-only**: it runs `chkdsk <volume>` without `/f` and returns
  the exit code (0 = no problem, 1 = repaired, 2 = cleanup needed, 3 = error /
  could not check) and a summary of the output, as text or `--json`. The process's
  exit code is the same value
- Cases such as a volume that is not mounted (no drive letter), is not NTFS, has
  BitLocker locked or mid-conversion, or is the running Windows' partition are
  returned as a check (Fail/Warn) with a reason and a remedy, and chkdsk is not run. An
  NTFS without a drive letter is refused because chkdsk cannot open it (assign a
  letter with `partmove letter` first)
- `--surface`: **only reads** the partition's whole range in 1 MiB units and lists
  the ranges that could not be read as offset/length (progress is the `--json`
  `progress` event `phase:"surface"`). No writes and no volume operations at all,
  so it also works on non-NTFS; the reads use the disk's raw reads as they are
- `--repair`: runs `chkdsk /f /x` (it locks and dismounts the volume, so on the
  running Windows' partition it always refuses). Both `--apply` and `--yes` are
  needed; without `--apply` it is a dry run of the repair plan. It is recorded in
  the run log too
- `--allow-system-disk`: allows `--repair --apply` against the disk holding the
  running Windows (apply to a system disk is refused by default. The read-only
  check and `--surface` work on a system disk as they are)

## ntfs-map (whole-volume NTFS map and consistency check)

`ntfs-map` reads a partition's whole NTFS from the disk's raw sectors. It lists
every in-use MFT record and attribute run (what lives on which cluster), and
checks its consistency with `$Bitmap`, and the volume's state. Read-only, CLI only; it is the
base of issue #13's offline shrink.

```
partmove ntfs-map <disk#> <part#> [--json]
```

- While it reads, it locks the volume and unmounts it so the metadata does not
  change. If open files keep it from locking, it fails without doing anything.
  Afterwards Windows remounts the volume on the next access
- What it checks for consistency:
  - no two attributes use the same cluster
  - `$Bitmap`'s in-use bits match the attribute runs exactly
  - `$MFT:$BITMAP` matches the records' in-use flags
  - each attribute's segments tile their VCNs with no gaps and their sizes fit
  - attribute lists and extension records point at each other
- What it checks as the state (if any one of these does not hold, an offline shrink is impossible):
  - `$Volume` has no pending processing (dirty etc.)
  - `$LogFile` is closed cleanly
  - `hiberfil.sys` holds no hibernation image
- Exit codes:

  | Code | Meaning | Remedy |
  |---|---|---|
  | 0 | Consistent, and the volume is quiescent | — |
  | 2 | Consistent, but not quiescent | `chkdsk`, mount and unmount once, resume from hibernation and do a full shutdown |
  | 3 | An inconsistency | — |
  | 1 | A structure it does not understand (it does not guess ahead) | — |
- These partitions are refused:
  - the running Windows' partition (cannot be locked)
  - BitLocker (the raw sectors are ciphertext)
  - not NTFS

## ntfs-shrink (offline NTFS shrink, experimental)

`ntfs-shrink` shrinks a partition and its NTFS offline down to `--size`. Every used
cluster past the new end is moved into free space before it. Files Windows'
shrink cannot move ($LogFile, the pagefile and so on) are covered too. CLI only;
this is stage B of issue #13.

```
partmove ntfs-shrink <disk#> <part#> --size <n> [--journal <file>] [--apply] [--yes] [--log <file>]
partmove resume [--journal <file>] [--apply] [--yes]     # resume an interrupted shrink
```

- The volume is locked and unmounted for the whole run. If open files keep it
  from locking, it fails without writing anything
- Before starting it runs the same scan as `ntfs-map` and makes sure the volume is
  consistent and quiescent (anything but 0 in the table above is refused)
- It writes in an order that survives a power loss:
  - first it sets the partition type to MOVING and hides both boot sectors
  - per extent: copy the data, write the record's image into the journal (WAL),
    write the record, and last update `$Bitmap`
  - the finish cuts `$Bitmap` and `$BadClus` down, rewrites the boot sector's
    size, and verifies the whole volume at the new size. Then it puts the boot
    sectors back and writes the GPT's length and type in one write
  - interrupted, `resume` continues from there (it finds the disk by GUID)
- The journal (`--journal`, default `partmove.journal`) and the plan file
  (`<journal>.plan`) go somewhere other than the volume being shrunk. On the same
  volume they are refused
- Refuses when:
  - shadow copies exist (of this volume, or with their diff area on it). Moving
    clusters would break them. Delete them with `partmove shadows --delete` first
  - the running Windows' partition, BitLocker, not NTFS
  - `--size` is not a multiple of the cluster size, or not smaller than now
  - a shape v1 cannot handle:
    - $MFT's own data would need to move
    - a packed record's runlist would need to grow (extending an attribute list
      is outside v1)
- What was verified on VHDX (512 B / 4Kn):
  - two forced interruptions followed by `resume` completing
  - shrinking once more right after
  - growing it back to the original size with Windows' extend
  - at every stage `chkdsk` and `ntfs-map` are clean and every file's hash matches

### `--preos`: shrink C: at boot time

```
partmove ntfs-shrink <disk#> <part#> --size <n> --preos [--allow-system-disk] [--apply] [--yes]
```

C: cannot be locked while Windows is running, so `--preos` reserves the shrink
for the PreOS (boot-time run) at the next restart. The reserve and run flow is
the same as `move --preos` (`preos --status` / `--cancel` / `--rearm`; while C:
is involved the default boot entry is pinned).

- At reservation (host):
  - the same refusals as `ntfs-shrink` (BitLocker, not NTFS, shadow copies) plus
    the hibernation check
  - it reads the live volume and estimates. When no plan can be made ($MFT in
    the way and so on) it refuses. When the read is too racy to estimate it only
    warns
  - **Reserved storage**: Windows keeps several GB of reserved storage on C:,
    and NTFS does not let other files use it. A size that would leave less than
    "the NTFS reservation + 256 MiB" free after the shrink is refused (the 256 MiB
    only when the volume holds Windows) (shrinking too far leaves 0 usable free
    space and Windows can write nothing. In VMware verification, a build without
    this check failed to start services like Windows Search). To shrink further,
    disable reserved storage first with `DISM /Online /Set-ReservedStorageState
    /State:Disabled` (in the VMware check, disabling it and shrinking 4 GiB under
    Windows' minimum size moved 384 MiB of data, and boot, files and scan were all
    fine). A volume without Windows shrinks keeping only the NTFS reservation
    (a few MiB)
- In PreOS:
  - the reserved-cluster count is read again from the mounted volume (unreadable
    is refused), the volume is locked, and the quiescent volume is scanned before
    planning. If no plan can be made it fails without writing anything
  - a shadow copy made after the reservation (a VSS store file in `System Volume
    Information`) is refused. There is no VSS service in PreOS
  - the shrink's journal (`shrink.txt`, the plan `shrink.txt.plan`) goes next to
    the queue. After a power loss the next PreOS boot continues it. While the
    shrink is mid-way, `--cancel` is refused
- Limitation: a snapshot of C: whose diff area is on another volume, made after
  the reservation, is invisible to PreOS. Do not create System Restore points
  between the reservation and the restart

## fsconvert (filesystem conversion: FAT/FAT32 ↔ NTFS)

`fsconvert` converts in both directions (CLI only, issue #82):

```
partmove fsconvert <disk#> <part#> --to ntfs  [--force-system] [--apply] [--yes] ...
partmove fsconvert <disk#> <part#> --to fat32 --stage <X:\dir> [--accept-loss] [--apply] [--yes] ...
```

### FAT/FAT32 → NTFS (`--to ntfs`)

- Runs Windows' own `convert <letter>: /fs:ntfs /x` (a drive letter is needed;
  `/x` force-dismounts the volume)
- **Irreversible**: there is no way back from NTFS to FAT32 (the confirmation
  states so too)
- Dry run is the default; `--apply` is the usual serial confirmation + run log
- Refusal rules: the source is not FAT/FAT32 (NTFS is "no conversion needed",
  exFAT etc. "unsupported"), no drive letter (`partmove letter` is suggested), the
  running Windows' partition, ESP, MSR, recovery, BitLocker, pagefile (the same
  protection matrix as delete/format; what `--force-system` lifts is lifted the
  same way), not enough free space for the NTFS metadata (about 1% of usage, at
  least 50 MiB as a guide). If the volume is dirty it warns and recommends
  `partmove check --repair` first
- After converting it reads the filesystem name back and confirms it is NTFS

### NTFS → FAT32 (`--to fat32`)

`convert` has no reverse direction, so it converts in the same 3 steps as
recluster — "verified staging → reformat → move back" (journal is
`kind=fsconvert`, resumed by `resume`):

1. **stage**: moves every file to `--stage` (a folder on another NTFS volume)
   (copy → SHA-256 verify → final name → delete source)
2. **format**: quick-formats to FAT32 with FormatEx. GPT entry, label and drive
   letters stay as they are
3. **restore**: moves the staging folder's contents back (only plain streams are
   written to FAT32). The staging folder is not deleted until everything is back —
   wherever it stops every file stays whole on one side or the other

- Some things cannot live on FAT32. **Files of 4 GiB or more are always refused,
  even with `--accept-loss`**. The other losses — alternate data streams,
  non-default ACLs, hard links (they become separate copies), junctions/symlinks,
  EFS, compression, the sparse attribute, names FAT cannot use (reserved names,
  trailing dots/spaces, forbidden characters), overlong paths — are enumerated
  with counts in the dry run, refused without `--accept-loss`, and warned but
  proceeded with it (the enumerated things are lost or dropped)
- `--stage` must be on NTFS **on another volume** (so the staged backup keeps the
  ADS and ACLs whole). Short free space, on the target's own volume, or a drive
  root are refused
- FormatEx cannot make a FAT32 on a volume over 32 GiB → refused. A small volume
  that cannot satisfy FAT32's minimum cluster count (65525) is refused too
- Right before the format, the staging folder's file and byte counts are
  re-checked against the journal, and if they disagree it does not format
- Files in use, unsupported reparse points, the running Windows, ESP, MSR,
  recovery, pagefile and BitLocker are refused under the same protection matrix
  as recluster (`partops::Op::FsConvert`)
- The journal cannot be placed inside the target partition or the staging folder

## Boot-time run (`move --preos` / `allocate --preos`) — runs that can move even C:

Moves of volumes the running Windows cannot lock, including C: itself, and an
`allocate` whose donor, target or in-between partitions include C:. The targets are
**move and allocate**; `merge --preos` and `split --preos`, which queue file moves,
use the same reservation mechanism (see their sections. PreOS for standalone
`create`, `delete`, `format` is a later stage).

```
partmove move <disk#> <partition#> (--to <offset> | --by <+/-size>) --preos --apply [--yes]
partmove allocate <disk#> --from <part#> --to <part#> --size <n> --preos --apply [--yes]
partmove preos --status     # show the reservation and run state
partmove preos --cancel     # cancel the whole reservation (nothing happens if it has not restarted yet; refused while a move is in flight)
partmove preos --rearm      # interrupted by a power loss or failed midway → boot the same image once more
```

Of `allocate --preos`'s plan (shrink donor → slide the partitions in between right
→ extend target), the parts only PreOS can do are queued in one queue. **The donor's
shrink runs online on the running Windows at reservation time** (the same
`Resize-Partition` path as a normal allocate. Even the running C: can be shrunk).
Inside PreOS there is no NTFS shrink (a diskpart shrink reproduced a failure inside
the image, so it is not used). When the shrink succeeds, that step is recorded in
the queue as already done (`done=1`), and PreOS executes only the moves and the
extend. The extend is not diskpart either but its own: the GPT entry's length is
grown in a single `IOCTL_DISK_SET_DRIVE_LAYOUT_EX` and then NTFS is extended with
`FSCTL_EXTEND_VOLUME` (the flow already verified by restore --part: lock/dismount →
wait for remount → extend). The order is confirm → online shrink → re-validate on
the post-shrink layout → write the queue → stage the image → arm the boot; arming
comes last. If it fails after the shrink it exits with "the donor is already shrunk
and free space is left" plus the next steps spelled out (neither the arming nor the
queue remains). A queue containing an unfinished shrink is refused on the PreOS
side (stale/invalid queue).

"The running Windows itself is being moved" is downgraded to a warning, but the
shrink bound is the same one as an online shrink (the shrink itself runs online).
The other refusals (BitLocker, pagefile, unsupported disks and so on) are also as
before. An extend target that is BitLocker is refused (the PreOS image has no
BitLocker driver and ciphertext cannot be extended. The shrink side runs online so
it is fine if unlocked). If a recovery partition to move is the running WinRE, it
is refused because the disable/re-enable cannot be queued — run `reagentc
/disable` first, reserve, and after the run re-enable it pointing at the moved
recovery partition with `reagentc /setreimage ... /enable`.

Flow:

1. Plan and confirm on the host as always (the `--apply` confirmation is where you
   agree. The PreOS side never asks anything)
2. After the confirmation, the operation is written as a signed queue (its location
   is picked in the order ESP → recovery → data → another disk, limited to
   partitions that do not overlap the range being written. The overlap check runs
   both when the queue is written and when PreOS boots). At the PreOS-boot
   verification, a partition created after the reservation inside the range the
   queue writes (a move's source and destination, the range an extend grows into)
   is refused, and an extend re-checks that its grown range is still free right
   before writing (#99)
3. From the local `winre.wim`, a WinRE-derived image with partmove.exe and the
   boot script injected is rebuilt every time and placed on a partition the
   operation does not write (in the order recovery partition → C: → another
   NTFS/FAT partition. Only when nothing but the moving C: has room is it placed
   on C:, with a warning that a power loss then needs the WinPE media)
   (an environment without winre.wim is refused, with guidance to make one with
   ADK's `copype` + `MakeWinPEMedia`)
4. A temporary BCD entry is made by copying the registered WinRE entry, and
   `bcdedit /bootsequence` arms it for "the next one boot only"
   (the registered WinRE entry is not modified. `reagentc /boottore` is not used.
   `{bootmgr}`'s default is temporarily rewritten by PreOS only while C: is
   moving — see 6 below)
5. **It does not restart by itself.** At the next restart PreOS executes the
   queue, leaves the result in `result.txt` and returns to Windows. On success
   the staged image (`preos.wim`, its location recorded in `image.txt`) is also
   deleted by PreOS. On failure or interruption it is kept for `--rearm` (up to
   v0.3.9 it stayed on a data partition even after success. #75). Each step and
   copy progress every 5% is appended to `run.log`, shown by `partmove preos
   --status`. `--status` only reads and gives the whole thing 5 minutes (2 minutes
   for the ESP mount, 1 minute for `bcdedit`). Right after an unexpected power
   loss Windows may still be busy repairing the ESP and so on; instead of waiting
   there, it returns with an error saying which stage it stopped at (#60).
   Setting the environment variable `PARTMOVE_TRACE=1` prints each stage with a
   timestamp to stderr
6. A crash midway is resumed by the journal (PreOS always comes back via `wpeutil
   reboot`). PreOS records its boot count in `boots.txt` on every boot, and up to
   the 2nd boot it re-arms itself for the next single boot right at the start
   (`bcdedit /bootsequence`, cleared at the end of the run). After a power loss it
   lands back in PreOS and continues, so even a C: move needs no one in front of
   the machine. The 3rd boot does not arm (boot-loop prevention): if that one also
   crashes, `--rearm` from Windows (the count is reset and the next boot counts as the 1st).
   Right before a step that moves C:, PreOS switches `{bootmgr}`'s default to its
   own entry (the original default is saved in the queue's `default.txt`). When
   that step ends, or the run ends (success or failure), it is put back. While C:
   is half moved, wherever the power goes (mid-WinPE-boot, at the 3rd boot or
   later) the next boot comes back to PreOS. Cleanup on the Windows side such as
   `--cancel` also puts the default back if it is still there
7. While a move is in flight (`interrupted`, or `failed` mid-move), `--cancel` is
   refused: only that journal knows how far the copy got, and dropping it would
   leave the partition MOVING and hidden. Fix the cause, `--rearm` → restart to
   run it to the end (a `--rearm` after a failure deletes result.txt before
   arming again)

**Once reserved, "restart", not "shut down" (#99).** With fast startup enabled
(the Windows 10/11 default), a shut down hibernates the Windows kernel to
hiberfil.sys. The resumed Windows trusts the partition table and filesystem caches
in memory, so the disk PreOS rewrote in between is corrupted. Therefore:

- At reservation: if hibernation or fast startup is enabled, a "use restart"
  warning is shown (the `preos_hibernation` check). When the running Windows'
  system volume is BitLocker-encrypted and hiberfil.sys exists it refuses — the
  PreOS image has no BitLocker driver and cannot tell whether it is hibernated.
  Disable hibernation with `partmove hibernate --off --apply` (a button in the
  GUI), reserve, and put it back with `powercfg /h on` when done
- Non-system-volume BitLocker volumes are also unreadable from PreOS (another
  hibernated Windows is invisible). So they are checked one by one at
  reservation: unlocked with no hibernation image in hiberfil.sys passes.
  However, an encrypted volume that has Windows installed on it never passes
  (booting and hibernating it after the reservation is invisible to PreOS).
  Locked, unreadable, holding a hibernation image, or on a non-GPT disk (cannot
  be checked in PreOS) are all refused
  (the `preos_encrypted` check. Unlock it, boot and fully shut down the
  hibernated Windows, or remove that disk and reserve again). A disk that cannot
  be opened or whose partitions cannot be read (an empty card-reader slot
  excluded) is refused too, because it cannot be checked
- Unencrypted other volumes also have their `hiberfil.sys` read at reservation.
  Holding a hibernation image or being unreadable, or being an NTFS partition
  with no volume surfaced (an offline disk and so on), refuses before the queue,
  image or boot entry is written (before the shrink with `allocate --preos`)
  (the `preos_other_hiber` check). PreOS checks once more at boot too
- At reservation, the reserving Windows' system partition (disk GUID, partition
  GUID, and whether hiberfil.sys existed then) and the list of checked BitLocker
  partitions are recorded in `windows.txt` next to the queue. `--rearm` re-runs
  the same checks and rewrites `windows.txt` (an encrypted C: that got
  hibernation enabled after the reservation stops here)
- Before its first write, PreOS reads the `hiberfil.sys` signature of every
  volume it can see (`HIBR`/`hibr` = hibernation image, `HORM` = a resume-every-
  boot image, `RSTR`/`rstr` = a resume that stopped midway, plus the older
  `wake`/`WAKE`/`watr`. A successful resume zeroes the header page). When the
  reserving Windows' system volume holds a hibernation image or cannot be
  checked, another volume (a different Windows) holds a hibernation image or its
  `hiberfil.sys` cannot be read, there is a BitLocker partition not in
  `windows.txt` (a disk attached after the reservation, say), or a disk's
  partitions cannot be read, it restarts **without writing anything** (not even
  result.txt, the log or the next boot's arming. The volume holding the queue was
  mounted by the hibernated Windows too), and the hibernated Windows simply
  resumes. `preos --status` shows "reserved, used but not run", so `--rearm` and
  restart (in the GUI, the "Resume" button on the banner)
- While C: is moving (while the default is switched to PreOS, or while C: is
  mid-move), the reserving Windows' own volume is not checked — refusing would
  either loop back at every boot or strand C: — and it continues. While the
  default is switched, other causes (another Windows hibernating — possibly after
  the switch) still refuse. Booting that Windows from the boot menu and shutting
  it down fully lets the move continue at the next boot. When the switch itself
  failed and the move is midway, refusing would aim the next boot at the Windows
  on the half-moved C:, so every cause is waived and it continues. The switch is
  not accepted from `default.txt` alone; bcdedit must show the boot manager's
  default is the PreOS entry being booted (if it cannot be checked it is treated
  as no switch and refused). A boot that reached that point passed this check,
  and no Windows has run since. `spec/PreOS.tla`'s NoWriteUnderHiber (write
  nothing under a hibernated Windows) is what is verified. BugNoHiberCheck, which
  drops the check, violates it
- Limitation: WinPE booting and mounting volumes cannot itself be prevented
  (NTFS may replay its log on mount). Always use "restart" after reserving
- Limitation: when C: is encrypted, all PreOS can rely on is the reservation's
  (or the `--rearm`'s) record that "hibernation is disabled". Enabling
  hibernation and shutting down after that is invisible to PreOS. Keep
  hibernation disabled until the run finishes (per the documentation the boot
  manager should resume Windows first, but that is unverified)
- Per the documentation, when a hibernation image exists the boot manager resumes
  Windows before it picks a boot entry (PreOS's bootsequence). In that case PreOS
  does not boot and the arming stays until the next restart. The VMware test VM's
  firmware does not support hibernation (S4), so the path from a real
  fast-startup shut down could not be verified; the refusal is verified with fake
  hibernation images (see the verification results below)

**Make WinPE media with `partmove media` before moving C:.** If a C: move stops
midway, Windows cannot boot from the half-moved C:, so even `--rearm` is
impossible. A power loss returns to PreOS through the default switch (6 above),
but when a step fails or the default could not be rewritten (`run.log` shows `not
pinning`), boot from the media and continue with `partmove preos-run`.
`spec/PreOS.tla` verifies that BugSysMoveBootLimit / BugSysMoveBootWindow (the
3rd-boot power loss and the mid-WinPE-boot power loss without the default switch)
are resolved by SysMoveFallback / SysMoveFallbackDeep. The price: if WinPE
crashes at the same spot every time in between, it keeps returning to PreOS past
the boot-count limit (Windows cannot boot from the half-moved C: either, so the
media is what fixes it)

**Note:** when moving C:, the PreOS image is placed outside C: (the recovery
partition, or if there is none, a data partition like D:). Recovery partitions are often
barely bigger than winre.wim, so leave about 1 GB free on another partition. If only C:
has room, the image is placed on the moving C: (the `no room for the PreOS image
outside` warning), and a power loss mid-move means bootmgr cannot read the image
from the half-moved C: (0xc000000f). Then run `partmove preos-run` from the media.
Up to v0.3.9, with no room on the recovery partition it always went on C:, so a
C: move could not resume automatically (#63)

BitLocker: an encrypted partition (including C:) can be moved still encrypted via
a boot-time run (the image has the BitLocker driver fvevol disabled). The running
Windows' C: is reserved after suspending protection (`manage-bde -protectors
-disable C: -RebootCount 2`. With protection enabled it refuses before reserving
and guides the steps). The queue is placed on an unencrypted partition (usually
the ESP). See "BitLocker / device encryption" below

In the GUI: when a "Move partition" plan is refused for "Windows is using it" or
BitLocker, a "Restart and run (boot-time run)" offer is shown. After reserving
you can pick "Restart now" (restarts in 10 seconds after one more confirmation)
or "Restart later". Reservations, interruptions and results are announced on the
home screen's banner at startup, where cancel (`preos --cancel`), resume (`preos
--rearm`) and restart are available. While a move is in flight (interrupted, or
failed midway) no cancel is shown, only resume. A plan involving C: comes with
guidance to make the WinPE media first.

## WinPE boot media (`partmove media`) — for when Windows does not start

Builds a manually booted WinPE media by injecting partmove.exe, ssdclone.exe and
a launcher that opens an interactive shell into the local `winre.wim` (the same
image source as PreOS). Used when Windows no longer boots, or for operations you
do not want the running Windows to interfere with. It does not run a queue and does not
reboot automatically — it boots to a command prompt with a banner and waits,
with partmove / ssdclone on PATH (a leftover PreOS queue can be run with
`partmove preos-run`). UEFI, x64 only. An environment without winre.wim is
refused with the same ADK guidance as PreOS. Like PreOS it is an image with the
BitLocker driver (fvevol) disabled, so a move of an encrypted partition can
continue — in exchange, BitLocker volumes cannot be unlocked there.

First prepare the media yourself: a USB stick you formatted as FAT32 (partmove
neither formats nor creates partitions).

```
partmove media --to E: [--apply] [--overwrite]            # write directly to a FAT32 volume
partmove media --dir <folder> [--iso <file>] [--apply]    # create the tree in an empty/new folder
partmove media --iso <file> [--apply]                     # build up to a .iso with the ADK's oscdimg
```

- `--to`: writes the 4-file media tree (`\EFI\Boot\bootx64.efi`,
  `\boot\boot.sdi`, `\sources\boot.wim` and the generated
  `\EFI\Microsoft\Boot\BCD`) onto an existing FAT32 volume. Anything but FAT32, a
  volume on the system disk, a volume holding a PreOS queue, short free space and
  existing files (without `--overwrite`) are all refused
- `--dir`: creates the tree in a folder, for burning or converting yourself
- `--iso`: only on a host with the ADK's oscdimg.exe. Makes a UEFI-bootable .iso
  (nothing is downloaded. Without oscdimg or efisys.bin it refuses with the
  reason)
- Without `--apply` it only shows the plan (image source, each file's size, free
  space). Administrator rights are needed (DISM mounts the image)

Secure Boot: the boot manager is Microsoft's signed `bootmgfw.efi`
(`C:\Windows\Boot\EFI`) used as it is, so it can boot with Secure Boot still
enabled.

The GUI's left nav "WinPE boot media" does the same. The destination is one of
three — a FAT32 volume (only ones not on the system disk can be picked), an empty
folder, or .iso — and without oscdimg.exe .iso cannot be picked. The plan shows
the image source, each file and size, and the total and free space; refusals are
shown as check items with a reason and a remedy. Boot the finished media by
picking the USB stick in the firmware's boot menu (Secure Boot stays enabled). It
boots into a command prompt where partmove / ssdclone can be used.

Normal media runs nothing automatically at boot. Only media built with the
environment variable `PARTMOVE_MEDIA_TEST_HOOK=1` carries a test hook that looks
for `\media-test.cmd` on every drive and runs it at boot (for VMware tests only.
Do not set it on everyday media).

## Diagnostics (`partmove diag`) — for bug reports

```
partmove diag [--out <zip>] [--json]
```

It only examines and changes nothing (no writes to any disk, the BCD or the
recovery environment). Run as administrator, it makes a zip collecting the
following (default `disk-manage-diag-<date-time>.zip` in the current folder. In
the GUI, "Create diagnostics file" under "Report a problem" on the log screen
makes it in `%ProgramData%\disk-manage\diag\` and shows it in Explorer).

| File | Contents |
|---|---|
| `manifest.txt` | partmove's version, the creation date, each file's description and size (with the reason for anything it could not get) |
| `system.txt` | Windows edition and build, firmware (UEFI/BIOS), WinPE or not, administrator or not, locale |
| `disks.txt` / `disks.json` / `list-<N>.txt` | `partmove disks` (`--json`) and each disk's `partmove list` |
| `preos-status.txt` | `partmove preos --status` (run log included) |
| `bcdedit-enum-all.txt` / `reagentc-info.txt` / `manage-bde-status.txt` | BCD, recovery environment, BitLocker states |
| `partitions.txt` / `volumes.txt` | `Get-Partition` / `Get-Volume` |
| `logs/` and `programdata/` | Run logs, journals and state files under `%ProgramData%\disk-manage` (only the tail of anything over 8 MiB) |
| `cwd/partmove.journal` | The journal in the current folder (if any) |
| `preos-queue/` | The PreOS queue (queue / journal / result / run.log etc. on the ESP. Only when a reservation exists) |

**Masking:** disk serial numbers are replaced with `<serial-1>` and so on, user
names (including the name in `\Users\<name>` paths) with `<user>`, and the computer name
with `<computer>` before going into the zip. Volume GUIDs, partition sizes,
BitLocker protector IDs and so on remain, so check the zip's contents before
attaching if it concerns you (the recovery password itself is not included).
Each command has a time limit (2 minutes for Windows tools, about 7 minutes for
partmove's own lists); a stuck one is written into the manifest as an error and
the rest is collected anyway.

## Safety design

| Mechanism | Why |
|---|---|
| Before copying, the GPT type is changed to the dedicated GUID (`MOVING`) | Even after a crash and a reboot, Windows does not mount or repair a filesystem at a half-done position |
| On top of that, the OEM ID of the NTFS primary and backup boot sectors is rewritten to `PARTMOVE` and restored at completion | With only the type change, Windows was seen to mount the NTFS at the old position and write the backup boot sector back over already-copied data (seen in a VM power-loss test) |
| At completion, the destination's primary and backup boot sectors are restored before the GPT is rewritten. The exception is a left move by "length − 1 sector": the backup boot sector is restored after the GPT (if the destination volume is already mounted then, it is locked, unmounted and rewritten) | From the moment the GPT is rewritten, Windows can mount the destination volume. Once mounted, direct disk writes into that volume's range are refused (Win32 error 5). An online move once stopped at the very last write after 100% (seen in a VM, #103). In the exception case, the destination's backup boot sector overlaps the first sector the GPT still points at. Restoring it first means a power loss at that instant makes the old position look like NTFS (found by TLA+ and PBT) |
| The disk's write cache is flushed after each chunk's write, before the journal is saved | Prevents a power loss with the journal ahead while the data is still in the cache |
| The volume is locked + dismounted and held to the end | Prevents writes and a remount during the move |
| With NTFS, the on-disk `$Bitmap` is read after lock + dismount, and only used clusters + the boot area are copied. That range is recorded in the journal | Skips copying free space. Once the copy has started, it always resumes over the same range |
| Chunk ≤ move distance | Re-copying a half-written chunk never damages uncopied source data (idempotent) |
| The journal is fsynced + atomically renamed per chunk | Resume is possible wherever it crashes |
| At resume, the GUID / position / length / type are checked against the journal | It does not copy blindly under a journal of another disk or another state |
| Start position and type come back in one single `IOCTL_DISK_SET_DRIVE_LAYOUT_EX` | There is no in-between state |
| The PreOS queue is SHA-256 + GUID verified, unsigned, in an administrator-protected place | It never writes under a tampered queue or a queue of another disk |
| The queue/journal's location is disjoint from every written range, re-verified at queue time and again at PreOS boot | Even on a single disk it can be placed without corrupting the journal |
| The BCD is a copy of the WinRE entry + a one-shot bootsequence | A data move never touches the default, and even on failure it always comes back to the normal boot |
| Only while C: is moving, `{bootmgr}`'s default goes to the PreOS entry (the old value saved first, restored on end/failure/cleanup) | It does not boot the Windows of a half-moved C: |

# ssdclone

```
ssdclone clone <src disk#> <dst disk#> [--apply] [--no-vss] [--no-verify] [--strict-writers] [--grow-c] [--decrypt] [--yes] [--log <file>]
```

- `--strict-writers`: aborts if even one VSS writer fails (the default warns and
  continues. See "Notes" below)

Procedure:

1. Attach the new SSD in a USB case or a free slot, then `diskpart` → `select
   disk N` → `clean`
2. `ssdclone clone 0 N` shows the plan (dry run) → `ssdclone clone 0 N --apply`.
   To migrate to a bigger SSD and grow C, add `--grow-c` to both
   ([below](#--grow-c))
3. Shut down, swap the SSD, boot
4. Use the extra space:
   - Cloned with `--grow-c`: the extra space is free right after C as
     unallocated. Extend with `partmove resize <disk#> <C:'s number> --by +<n>G
     --allow-system-disk --apply`, or extend C from an administrator PowerShell
     (with diskpart: `select volume C` → `extend`):
     ```
     Resize-Partition -DriveLetter C -Size (Get-PartitionSupportedSize -DriveLetter C).SizeMax
     ```
   - Cloned without it: the extra space stays unallocated at the end. Extend D
     with `partmove resize`, or slide recovery/D toward the end with `partmove`
     and then extend C

## --grow-c

When the destination is larger than the source, the partitions after C (the
running Windows' partition) — recovery, D and so on — are written shifted toward
the end together by the extra space (rounded down to a 1 MiB unit).

- The rear partitions keep their order, sizes, spacing, partition GUIDs and
  attributes, and because the shift is a multiple of 1 MiB the 1 MiB alignment
  is kept too. Their distance from the disk's end stays the same
- C and everything before it (ESP, MSR) stay at the same positions. The extra
  space ends up free right after C
- The copy and read-back verification are the same as a normal clone; only the
  write positions change. The disk GUID is the same too
- If the destination is the same size as the source nothing moves. A smaller
  destination moves nothing either (like a normal clone, it refuses if the last
  partition does not fit. Packing partitions to migrate to a smaller SSD is not
  supported)
- A moved NTFS volume has the hidden sectors (the partition's start LBA) of its
  boot sector (and the backup at the end) rewritten to the new position. To match
  the value `format` writes
- WinRE stays enabled even though the recovery partition moves. The BCD
  identifies partitions by GUID so it does not change, and ReAgent.xml's recorded
  location (offset) is automatically updated to the new position at the first
  boot (verified in a VMware test)
- Usable only when the source disk is the running Windows' disk (that is how C
  is identified)

C itself is not extended by ssdclone; after booting the swapped disk, extend it
with the standard Windows extend (`Resize-Partition` / diskpart `extend` /
`partmove resize` — all are the same `Resize-Partition` underneath). Extending a
running volume together with its partition table and NTFS is what Windows' own
implementation does most reliably, and there is nothing to gain by reimplementing
it. The approach of rewriting the NTFS metadata ($Bitmap, boot sectors and so
on) offline at clone time can corrupt the system volume if it is wrong — and the
read-back verification cannot detect it — so it is not used.

## Safety design

| Mechanism | Why |
|---|---|
| Disk GUID, partition GUIDs, positions and attributes are cloned as they are | BCD / MountedDevices / NVRAM boot entries stay valid. It boots just by swapping |
| The source disk is opened read-only | Even on failure or interruption the source is intact. Just run it again |
| NTFS is read from a VSS snapshot, used clusters only. Every NTFS volume being cloned goes into one snapshot set and the VSS writers are involved (`IVssBackupComponents`: GatherWriterMetadata → PrepareForBackup → DoSnapshotSet → check the writers' states) | Even while live, all volumes are at the same point in time. Apps with writers (registry, WMI, SQL Server and so on) flush and freeze their data right before the snapshot, so the copy is application-consistent. Free space is not read |
| The snapshot is non-persistent and auto-released (`VSS_CTX_BACKUP`). BackupComplete after the copy, AbortBackup on any other end | The snapshot only exists during the copy; even if ssdclone is killed, VSS deletes it (detecting a dead client can take a few minutes) |
| Auto-recovery is disabled (`VSS_VOLSNAP_ATTR_NO_AUTORECOVERY`) | With auto-recovery, files listed in the registry's `FilesNotToSnapshot` (`%windir%\SoftwareDistribution`, Outlook's `.ost` and so on) are removed from the snapshot and dropped from the clone |
| The backup type is copy (`VSS_BT_COPY`), no component mode | Whole volumes are cloned, so every writer is covered. Being a copy backup, notifying BackupComplete does not change the writers' backup history or log truncation (it does not disturb the normal backup operation) |
| Files the snapshot cannot freeze are not copied: the VSS store (`System Volume Information\*{3808876b-c176-4e48-b7ae-04046e6cc752}`), `pagefile.sys`, `swapfile.sys`, `hiberfil.sys`. The VSS store and hiberfil are zero-filled on the destination | VSS does not copy-on-write its own store, so even read through the snapshot its contents change during the copy (found as a verify failure in the VMware test). Zero-filling keeps stale shadow copies and old hibernation images off the clone |
| ESP / MSR and other non-NTFS partitions are raw-copied from the disk | |
| The destination's GPT is wiped first, then data → GPT (backup → primary → protective MBR) is written in that order | A stopped destination never looks like "a valid disk" |
| The GPT is rebuilt to fit the destination's capacity (the backup header goes at the destination's end) | It can migrate to a bigger SSD and to a smaller one (as long as the last partition fits) |
| Every copied range is read back and compared (skipped by `--no-verify`) | Detects bad writes on the destination |

Refuses when: destination = source, the destination is the running Windows' disk,
the destination has volumes, the source is not a basic GPT disk (MBR, dynamic,
Storage Spaces. A dynamic or Storage Spaces destination is refused too; an MBR
destination is fine since it can be wiped and used), source and destination have
different logical sector sizes, the last partition does not fit on the
destination, the running Windows' C: is BitLocker-encrypted (without `--decrypt`.
An in-use C: cannot be locked, and a raw copy would catch its live inconsistent
state. For the steps see "BitLocker / device encryption" below), or `--grow-c` is
given when the source disk is not the running Windows' disk.

Notes:

- Apps with VSS writers are cloned in an application-consistent state. Data of
  apps without writers is the same as "if the power had been cut at that instant"
  (consistent at the NTFS journal level; the app's data depends on each app's
  crash resilience). Close heavy apps first
- When a VSS writer fails (the failed writer's name, state and error code are
  shown), the default warns and continues. The filesystem stays consistent
  regardless of writers; that writer's data is only crash-consistent (the
  classic way, same as a power loss). Aborting instead would leave `--no-vss`
  (reading the live volume as is, an inconsistent copy) as the only option.
  `--strict-writers` aborts (the snapshot is discarded). Find the cause with
  `vssadmin list writers`, fix it and rerun
- Since auto-recovery is disabled, writers that repair their own data after the
  snapshot (Hyper-V, Exchange and so on) and unfinished TxF (transactional NTFS)
  transactions are cloned in their pre-repair, crash-consistent state
- Because the disk GUID is the same, with both attached Windows takes the
  destination offline (normal). The same applies when the source disk is
  attached externally after the swap. To use it as a second disk, run
  `Set-Disk -Number <N> -IsOffline $false` from an administrator PowerShell to
  bring it online (the completion message and the GUI's completion screen show
  the command)
- On the clone's first mount, a volsnap event 29 ("shadow copies were aborted
  on detection") can be recorded on an NTFS volume. It is the record of volsnap
  discarding the zero-filled VSS store; it does not recur, and VSS works
  normally

## BitLocker / device encryption

On recent Windows 11 PCs, "device encryption" (BitLocker) is often on from the
start. An encrypted partition (a boot sector showing `-FVE-FS-`) is handled as
follows without decrypting it (experimental):

| Operation | Handling | Conditions |
|---|---|---|
| Shrink / extend (`resize`, `allocate`'s donor and target) | Left to Windows (`Resize-Partition`). BitLocker supports shrinking/extending a still-encrypted volume. Right after an extend, BitLocker encrypts the new region in the background, so until that finishes (until `manage-bde -status` is back to "fully encrypted") the next shrink/extend is refused | Must be unlocked and not mid encryption/decryption. If locked, it refuses with the `manage-bde -unlock X: -RecoveryPassword <recovery key>` guidance |
| Move, at boot time (`move ... --preos`. C: too) | **Moved whole, still encrypted**. The boot-time run's image has the BitLocker driver (fvevol) disabled, so the ciphertext can be moved byte for byte. After the move it unlocks with the same password/recovery key. Because used-only regions cannot be picked on NTFS, the whole partition is copied (about 21 minutes for a 32 GiB C:) | Must not be mid encryption/decryption. The running Windows' C: must have protection suspended (`manage-bde -protectors -disable C: -RebootCount 2`. With protection enabled it refuses and guides the steps). Save the recovery key beforehand (`manage-bde -protectors -get C:`) |
| Shrink / extend at boot time (`allocate ... --preos`'s donor and target) | **Not possible**. Ciphertext cannot be resized (the image has no BitLocker driver), so it is refused. An encrypted partition that only moves is fine, same as a move | Decrypt it and reserve again (`manage-bde -off`) |
| Move, while Windows runs (`move`, `allocate`'s moves) | **Not possible**. It refuses without writing anything and points at a boot-time run (`--preos`, "Restart and run" in the GUI) or decrypting and then moving (`manage-bde -off`) | — |
| Clone (`ssdclone`), anything but C: | **Locked (dismounted) and copied whole**. Still encrypted on the destination, unlocks with the same password/recovery key | Must not be mid encryption/decryption. Files in use keep it from locking → refused |
| Clone (`ssdclone`), the running C: | In use and cannot be locked, so no raw copy. Clone it as plaintext with `--decrypt` (below), or decrypt it first and then clone | — |

On the clone, a data volume without auto-unlock appears locked. Unlock it with
the password or the recovery key (save it first with `manage-bde -protectors
-get D:`).

Why it cannot move while Windows runs: Windows' BitLocker driver (fvevol) blocks
direct disk writes into an encrypted volume's region. Verified in VMware: even
after locking the volume and unmounting it, even after rewriting the partition
type so it is no longer a volume, even after a restart, writes into the FVE
metadata area fail (`0x80310000` FVE_E_LOCKED_VOLUME and others), and writes to
the volume header are silently discarded with no error. The WinRE-derived image
carries the same driver. So when the boot-time run's image (and `partmove
media`'s media) is built, fvevol's service is disabled in the image's registry
and it is removed from the volume's filters (`LowerFilters`). Inside that image
an encrypted volume is just a byte string, and it can move. In exchange,
BitLocker volumes cannot be unlocked in that image/media (`manage-bde -unlock`).
(A clone can be copied still encrypted even on Windows, because the destination
has no volume yet and reads are not blocked)

Even mid-move the volume header (`-FVE-FS-`) is hidden (the first and last
sectors, same as NTFS) and restored at completion. If the power goes midway,
rerunning finishes the rest (every mid-operation crash covered by PBT).

When the running C: is encrypted, ssdclone refuses already at the dry run
(without `--decrypt`) and shows the next steps:

1. Check each volume's state with `manage-bde -status`
2. Save the recovery key: `manage-bde -protectors -get C:`. Save it somewhere
   other than this disk (if device encryption was enabled via a Microsoft
   account, it is also at https://aka.ms/myrecoverykey)
3. Decrypt it with `manage-bde -off C:` (Settings > device encryption > off
   does the same) and wait until `manage-bde -status` reports "Fully Decrypted".
   It proceeds in the background and the PC stays usable
4. `ssdclone clone 0 N --apply`
5. Once booted from the new disk, re-encrypt with `manage-bde -on C:
   -RecoveryPassword` (or on in Settings) and save the new recovery key. The old
   disk stays decrypted, so wipe it or re-encrypt it before reuse or disposal

### `--decrypt`: clone without decrypting first (experimental)

An unlocked BitLocker volume reads as plaintext NTFS through the volume device
and its VSS snapshot (the disk holds ciphertext). With `--decrypt`, ssdclone
copies only the used clusters from that plaintext view and makes a **normal,
unencrypted NTFS on the destination**:

```
manage-bde -unlock D: -RecoveryPassword <recovery key>   # unlock it first if locked
ssdclone clone 0 N --decrypt --apply
```

- Each volume's conversion state is checked with `Win32_EncryptableVolume`
  before running, and **even one locked, mid-encryption or mid-decryption
  volume refuses it**. The target is only "fully encrypted + unlocked"
- Cannot be combined with `--no-vss` (plaintext is only readable through the
  snapshot)
- "Used space only" encryption works as it is (the plaintext view shows the
  whole NTFS regardless of the conversion state)
- The plaintext view only reaches the last NTFS cluster. The FVE metadata area
  beyond it is zero-filled on the destination (a plaintext destination does not
  need it), and the backup boot sector at the volume's end is rewritten as the
  boot sector's copy
- The destination is a plain disk with no encryption once it boots. **The new
  disk becomes readable by anyone**, so turn BitLocker back on right after
  booting and mind physical custody until then. Warnings are shown before and
  after the run
- A volume without a drive letter can be unlocked by its volume GUID path, like
  `manage-bde -unlock \\?\Volume{...}\ -RecoveryPassword ...`

# Supported environments

| Environment | Status |
|---|---|
| Windows 11, basic GPT disk, 512e (512 B logical sector) | **Verified**. The Windows 11 evaluation (26300) system disk was cloned through VSS and the clone booted on its own on VMware (below). The VHDX tests on the host pass too |
| 4Kn (4096 B logical sector) | **Verified (VHDX)**. On a 4Kn VHDX, partmove moves (including mid-crash → resume), MBR ⇔ GPT conversion and a 4Kn → 4Kn clone pass (re-checked after the boot-sector read fix #104). Not verified on a physical 4Kn disk |
| MBR disk | **Refused** (move, clone, create and so on). Fails clearly with `disk N is an MBR disk`. On a data disk, though, `partmove convert --to gpt` makes it GPT without erasing the contents ([convert](#convert-mbr--gpt-conversion). For the running system disk, MBR → GPT goes through mbr2gpt with `--to gpt --allow-system-disk`; GPT → MBR is not supported) |
| Dynamic disk (LDM), Storage Spaces | **Refused**. Detected by the GPT type GUID / MBR type byte: `dynamic disks are not supported` / `Storage Spaces are not supported`. The tool does not interpret metadata whose volumes can span disks (covered by unit tests. Not run on a real disk because `convert dynamic` is unusable on this Windows) |
| Cloning between different logical sector sizes (512 ↔ 4Kn) | **Refused**. GPT and NTFS boot-sector LBAs count in logical sectors |
| Windows 10 | **Partially verified** (not refused). Windows 10 22H2 evaluation, as the second OS of the dual-boot VM, booted as is from a partition partmove had moved ("Dual boot" below). Running partmove, ssdclone or the GUI on Windows 10 is not verified |
| NVMe under Intel RST / VMD (RAID mode) | **Not verified**. Whether disk-number enumeration and the IOCTLs get through is unchecked |
| Display language | **Japanese and English**. The GUI's and CLI's messages (check names, reasons and remedies, errors) are Japanese when Windows' display language is Japanese, English otherwise. The environment variable `DISK_MANAGE_LANG=ja` / `en` fixes it (the GUI passes its own language to the CLI through this variable). `--json` keys and the checks' `id`/`code` are the same in either language |
| BIOS (legacy) boot PCs | **Boot-time run and the WinPE boot media are not supported** (UEFI only). A BIOS-booted system disk is MBR, and MBR disks are outside the move/clone targets anyway, so a BIOS-only boot path would have no use case. Windows 11 also requires UEFI. The features that operate on data disks from a running Windows work regardless of firmware |
| ARM64 (Windows on ARM) | **Not supported** (x64 binaries only). There is no ARM64 physical-machine or VM test environment, and the WinRE / boot files (`bootaa64.efi`) would be handled differently. Running under x64 emulation is unverified too. Open an issue if you want it |
| Physical disks in general | **Little actual track record**. `allocate` completed on a SATA SSD 480 GB system disk from the GUI (D: → C: 19 GiB) and the CLI (20 GiB). `partmove move`, `allocate` and `ssdclone` (as the destination, data clone only) completed on a 32 GB SD card in a USB card reader ("Physical machine" below). Boot-time run, the WinPE boot media, booting a system disk cloned by `ssdclone`, and NVMe are unverified in a physical environment (#57). Verified on VHDX and VMware virtual disks |

# Verification

## Test status by feature

✅ = verified, — = not verified. VHDX is a virtual disk attached to the host, VMware is
run from the running Windows 11 inside a virtual machine, and physical is real disks
(a SATA SSD 480 GB system disk and a 32 GB SD card in a USB card reader).

| Feature / item | VHDX | VMware | Physical | Notes |
|---|---|---|---|---|
| **Extend C:** (`allocate`, GUI) | — | ✅ 30 GiB | ✅ 19 GiB | On VMware the real GUI was driven through WebView2. On the physical machine the WinRE step failed on v0.3.2 and a v0.3.3 resume completed it |
| Extend C: (`allocate`, CLI) | — | ✅ 30 GiB | ✅ 20 GiB / USB 1 GiB | The GUI calls this CLI internally. The physical-machine log is in the "Example" sections. The USB run is shrink → slide ×2 → extend on a disk other than the system disk |
| Moving on the running system disk | — | ✅ | ✅ | Sliding D: and the recovery partition while C: is in use |
| Partition move (`partmove move`) | ✅ 512e / 4Kn | ✅ | ✅ USB | On USB, 12 GiB on the SD card moved +2 GiB. On the system disk it ran as part of `allocate`. The used-clusters-only NTFS copy (#31) was verified in the VHDX move, crash-resume, 4Kn and allocate (an empty 300 MiB NTFS copied only 11.1 MiB) |
| Resuming interrupted work (`resume`) | ✅ kill → resume | ✅ error → resume | ✅ error → resume | A power loss itself is covered by model checking and PBT |
| Moving the recovery partition and re-enabling WinRE | — | ✅ | ✅ | VMware covered both the setup-style WinRE (the v0.3.3 fix) and the `/setreimage` style |
| Dual boot (the Windows on the moved D: boots) | — | ✅ Win10 | ✅ Win7 | On the physical machine, after two moves (39 GiB total) the Windows 7 on D: booted as is. No BCD fix needed |
| Moving the pagefile to C: (GUI button, reboot, cancel) | — | ✅ | ✅ | The refusal when C: is short was verified on VMware |
| Refusals in the pre-checks (pagefile and so on) | — | ✅ | ✅ | Reason and remedy shown in the GUI |
| Refusing MBR, dynamic disks, 512 ↔ 4Kn | ✅ | — | ✅ MBR | The disk staying untouched was checked too. On the physical machine, an MBR SD card (`move`, `ssdclone` destination) and an HDD (`allocate`) |
| Create / delete / format partitions | ✅ | — | — | NTFS/exFAT format, deleting a mounted one, refusing ESP/MSR/recovery and lifting it with `--force-system` |
| Partition copy (`copy`) | ✅ | — | — | A mounted NTFS copied through VSS to a second VHDX same-size and +1 GiB (NTFS extended), hashes + chkdsk, refusals. Placement, size rules and crash order are PBT |
| Backup / restore (`backup` / `restore` / `image-info`) | ✅ | — | — dry run only | A VSS backup (compressed and not) → image-info --verify → `--new` restore to a second VHDX and a `--part` overwrite of a bigger existing partition + NTFS extend, hashes + chkdsk, the refusals of a damaged image and output-on-target. Format round-trips, 1-byte corruption and truncation detection are unit tests. For incrementals (`--base`), a chain of full → change → incremental 1 → change → incremental 2 (compressed) was built; restores from incremental 2 and from incremental 1 each match that point's files by hash + chkdsk, an incremental is much smaller than a full, and a damaged or missing middle link, a `--base` of a different partition and an invalid `--base` link are refused without writing — all on VHDX (`tests/backup-incr-vhdx-test.ps1`). The block-map diff, chain resolution, block picking and a v1 base's map re-derivation are unit tests; "any write sequence → a full + n incrementals → restore == the last state" is PBT (`tests/image_pbt.rs`) |
| Scheduled backups (`schedule`) | — | ✅ | — dry run only | CLI only. The definition's machine-text round-trip, name/time/weekday/path/control-character validation, the task XML, next-run time, the strict file-name pattern, chain building, the full/incremental decision, chain-granular keep selection and the last.txt round-trip are unit tests; "retention picks neither the chains it keeps nor files it does not own, the newest chain always survives whole, an incremental's base is always the tip of a structurally complete chain, and a prefix-matching different definition name (`data` vs `data-x`) is never touched" is PBT (`tests/schedule_pbt.rs`). Refusing an exe outside the install, the dry-run decision display and refusing an unprotected definitions folder (fail closed) were checked on the host. The SYSTEM task run, the incremental/full switch, retention, the image DACL, `list`'s last display, non-interference between twin definitions, icacls refusals (definitions folder and destination), creating the destination folder, refusing a user-modifiable existing folder/junction, never taking a user-writable valid image as a base or a delete target, refusing (writing nothing) when a different volume (with a folder identical to the one add made) or a byte-level copy of the destination volume (same volume GUID, key swapped or missing) arrives on the destination's drive letter, and `remove` — on VMware (`tests/vmware/schedule-test.ps1`) |
| Drive letter / label / type / attributes / alignment check | ✅ | — | — | `letter`/`label`/`set-type`/`set-attr`/`align-check` and refusals (the running Windows, MSR, MBR and so on). A FAT32 label is stored in uppercase |
| Shrinking / extending a partition (`resize`) | ✅ | — | — | Shrinking/extending a data partition; refusing a recovery partition (Windows cannot shrink it), non-NTFS and so on |
| Diagnosing what blocks a shrink (pagefile, hibernation, restore points) | ✅ restore points | — | — | On a request beyond the shrink bound it shows what blocks it and the remedy (`shadows --delete` / `hibernate --off`). The pagefile/hiberfil runs are unverified on VMware |
| OS migration (`ssdclone`) → boot from the clone alone | ✅ data volume | ✅ | ✅ USB destination (data) | Read-back verify, hashes, `Repair-Volume`. On the physical machine only a VHDX → SD card clone ran — not booted yet |
| Extending C: while migrating (`--grow-c`) | — | ✅ | — | |
| Migrating a BitLocker volume (`--decrypt`) | — | ✅ data / OS | — | Experimental |
| Cloning a BitLocker data volume still encrypted (`ssdclone`) | — | ✅ data | — | Experimental. Locked and copied whole → booted from the clone, unlocked with the original recovery key, hashes match (`boot-test.ps1 -BitLocker keep`) |
| Shrinking/extending a BitLocker volume, refusing a move while Windows runs | — | ✅ data | — | Experimental. Still-encrypted -128M/+128M, refused while locked, a move while running (dry run too) refuses without writing, hashes match after unlocking (`preos-test.ps1 -Stage bde`). VMware also confirmed that fvevol blocks raw writes |
| Moving a BitLocker volume still encrypted at boot time | — | ✅ data / C: | — | Experimental. Data (recovery password) +256 MiB → unlocks with the original recovery key, hashes match, NoErrorsFound (`-Stage bdemove`). C: (password-protected, no TPM) shrunk still encrypted → refused while protection is enabled → suspended, +256 MiB → booted from the moved C:, FullyEncrypted, hashes match, NoErrorsFound, WinRE enabled → extended, and encryption of the added space completed → BitLocker turned off (decrypted) (`-Stage bdec`) |
| Collecting diagnostics (`diag`) | — | ✅ | — | With a boot-time run reserved, the zip was made → the listing, logs, BCD and the PreOS queue are all there, no file failed to be collected, disk serials and the computer name are gone, `--json`, an existing `--out` is refused, not overwritten (`-Stage diag`). In the GUI too: "Create diagnostics file" on the log screen → ran elevated, the zip's path and count are shown, and the user name is gone (`dualboot-test.ps1 -Stage diaggui`). The masking rules are also PBT-verified |
| Display language (Japanese / English) | — | ✅ | — | On an English Windows 11 VM, the GUI starts in English as is, "Create diagnostics file" on the log screen works and no Japanese remains on screen (`-Stage diaggui -GuiLang en`). With `DISK_MANAGE_LANG=ja` the same VM is Japanese (the GUI's VM tests use it to compare the Japanese wording). Also verified: all 82 mock-UI screens shown in English keep no Japanese, and in English mode the CLI's checks and BitLocker guidance keep no Japanese (`tests/lang_en.rs`) |
| VSS snapshot | ✅ | ✅ | ✅ read only | On the physical machine, `examples/vss_probe.rs` on X: (HDD) |
| MBR ⇔ GPT conversion (`convert`) | ✅ 512e / 4Kn | — | — | A primary + 2 logicals round trip, mid-crashes in both directions → a rerun completes, hashes + chkdsk. Crash safety and the conversion rules are PBT too (below) |
| System-disk MBR → GPT (`convert --allow-system-disk`, via mbr2gpt) | — | ✅ BIOS → UEFI | — | Experimental. On a BIOS-booted MBR Windows 11 (System Reserved active + Windows + recovery 0x27, SATA): the refusals — no flag, `--json --apply` without `--yes`, and while BitLocker protection is enabled (dry run and `--apply`) — each left the disk MBR → with protection suspended the dry run passes with warnings and `mbr2gpt /validate` succeeds → `--apply` finished mbr2gpt in 23 seconds and partmove's post-verification passed (C: shrank by exactly 100 MiB with the ESP right after, every partition's start unchanged, recovery kept its recovery type) → the VM firmware switched to UEFI and booted: `winload.efi` boot, GPT, data hashes match, `Repair-Volume -Scan` NoErrorsFound, C: FullyEncrypted (protection still suspended), WinRE enabled, `--to mbr` refused → protectors deleted and recreated. The old System Reserved became basic data and got a drive letter (D:) on the first UEFI boot (`tests/vmware/mbr2gpt-test.ps1`) |
| Wiping a partition/disk (`wipe`), recovering a deleted partition (`recover`) | ✅ | — | — | A deleted NTFS detected by the fast/deep scans (high confidence, label) → recovered with a new GUID → hashes + chkdsk. A partition `wipe --verify --trim` (TRIM ran on VHDX), a whole-disk wipe removed the table too. The erase ranges, detection and refusal rules are PBT too |
| 4Kn disk | ✅ | — | — | |
| Boot-time run (`move --preos`, data partition) | — | ✅ | — | Reserve → reboot → moved by the WinRE-derived image → back to Windows. Cancelling the reservation (`--cancel`) removes the bootsequence too |
| Boot-time run (`allocate --preos`) | — | ✅ | — | A plan moving the running WinRE is refused. Two partitions made in the tail free space, `--from` the latter `--to Data` reserved → reboot → the image runs shrink + 2 moves + extend in one queue → each partition's position/length/hashes/scan checked (`-Stage calloc`) |
| Moving C: itself at boot time | — | ✅ | — | Windows boots from the moved C:; hashes, `Repair-Volume`, WinRE and BCD are fine |
| Power loss and auto-resume in boot-time run | — | ✅ | — | A mid-copy power loss → PreOS had re-armed itself and resumed/completed automatically. Three power losses in a row stop the re-arming → `--cancel` refused → `--rearm` completes. Three power losses in a row during a C: move → with the pinned boot default the 4th is PreOS too → completes → the default is back (`-Stage cfall`) |
| Refusing a boot-time run under a hibernated Windows (#99) | — | ✅ fake hibernation images | — | Experimental. A fake image starting with `HIBR` placed in the reserving Windows' `C:\hiberfil.sys` → reboot → PreOS writes nothing and reboots (the queue folder's file names/sizes/times unchanged, no log, the bootsequence consumed, Data unmoved), and `preos --status` reports "reserved, used but not run". Same with Data's `hiberfil.sys` (another Windows). Removing the fake image and `--rearm` → completes, hashes match, and the log records that it checked the reserving Windows' system volume. Making a partition at the destination after the reservation makes PreOS fail without moving anything, and that partition and its contents stay untouched (`-Stage hiber`). Because the VM does not support hibernation (S4), a real fast-startup shutdown is unverified |
| WinPE boot media (`partmove media`) | ✅ | ✅ | — | VHDX: the written files and BCD contents. VMware: it boots from the media alone and partmove runs |

## Test types

| Layer | What it covers | How to run |
|---|---|---|
| Model checking | `spec/PartMove.tla` (partmove's algorithm), exhaustively explored with TLC. Includes a crash at any point and arbitrary-order partial writes of a chunk's sectors. The invariants JournalSound / SourceIntact / MountableIsWhole / Done, and termination. Whether it can mount is judged by the NTFS boot sector in the first sector the GPT points at, not the partition type (the MOVING type alone cannot stop Windows from mounting) | `java -cp tla2tools.jar tlc2.TLC -config spec/Right.cfg spec/PartMove.tla` (also Left / Big / BigLeft / RightSmallChunk / LeftByLenMinus1. Bug* are deliberately violating configs. `pwsh -File spec/tlc.ps1` runs all of them) |
| Model checking (PreOS) | `spec/PreOS.tla`: the whole PreOS session (reserving, cancelling, re-arming, the one-shot bootsequence, PreOS's self-re-arm and boot-count limit, each PreOS step, a power loss at any point, booting the media). Each move is abstracted to the properties PartMove.tla proves (src / moving / dst, always completing from its journal). The invariants NoOrphanMove (a move in flight always has its journal) / InOrder / ResultTrue, and the liveness Completes (once reserved, the moves finish and it returns to Windows). NoLoop (after the limit's boot it arms nothing). SysMoveSelfArm shows a C: move completes by itself from two power losses without media. BugCancelOrphan (a cancel that drops the journal), BugSysMoveNoMedia (no self-re-arm, no media), BugSysMoveBootLimit (3 consecutive power losses) and BugSysMoveBootWindow (a power loss during WinPE boot) violate on purpose | `java -cp tla2tools.jar tlc2.TLC -config spec/PreOSSafe.cfg spec/PreOS.tla` (also PreOSLive / PreOSDataLive. Included in `spec/tlc.ps1`) |
| Model checking (allocate) | `spec/Alloc.tla`: allocate's composite operation (WinRE disable, shrink, moves, extend, WinRE enable), resumed from the composite journal after a power loss at any point. Any step can be cut between "done" and "recorded in the journal", so it checks that redoing a step accepts its own result (resize accepts the target size, a move the target position, WinRE the state `/info` shows). The invariants Sound / NoOrphan / NeverRefused / Covered, and termination. Bug* are the versions with each acceptance removed | `java -cp tla2tools.jar tlc2.TLC -config spec/AllocSafe.cfg spec/Alloc.tla` (also AllocLive / AllocMoveFirst. Included in `spec/tlc.ps1`) |
| Model checking (offline shrink, #13) | `spec/NtfsShrink.tla`: the procedure for shrinking past the files that cannot be moved. Moves used clusters inside the new end, rewrites the runlists and $Bitmap, truncates the volume. Includes a record with multiple runs, a record moving inside the MFT, record 0, which is mirrored in $MFTMirr (v1 moves neither $MFT's first run nor $MFTMirr), the record of the $Bitmap being truncated, and the new backup boot sector written where used data used to be; a power loss at any point, including mid-copy and mid-record-write. The invariants NoLoss / JournalSound / MountableIsWhole / DoneOK, and termination. The procedure: set the type to MOVING and mask both boot sectors → per extent: copy, write the image built from the current record into the journal, then write the record (and $MFTMirr), move $Bitmap, done → lastly truncate $Bitmap (its image journaled first too), the primary's size, its copy in the new backup boot sector, self-verify, unmask, then the GPT. Bug* (TypeOnly / NoWal / StaleImage / NoMirror / BackupEarly / BackupStale / DoneEarly) violate once each part is removed, and ShrinkDefended shows the self-verification stops DoneEarly from being published and the execution settles into completed or failed-stopped | `java -cp tla2tools.jar tlc2.TLC -config spec/ShrinkSafe.cfg spec/NtfsShrink.tla` (included in `spec/tlc.ps1`) |
| Counterexample check | Confirms TLC detects a violation with chunk > distance (`BugChunkTooBig.cfg`) and with no type change (`BugNoHide.cfg`) | same as above |
| Stateful PBT | `tests/pbt.rs`: operation-count-based crash injection on an in-memory disk (torn writes; the GPT/journal are reflected atomically or not at all). Each step of a random sequence of crash/resume/fake-journal/replan checks the same invariants as TLA+, and it ends with a full run (liveness) | `cargo test --release` |
| PBT | `tests/clone_pbt.rs`: a GPT build → write → parse of both copies matches the original; a 1-byte corruption in the header/entries is detected; a too-small destination is refused; the bitmap→runs conversion covers exactly the set bits; NTFS boot-sector parsing (all 256 spc values); `copy_extents` never writes outside the range and catches a garbled write in verify; verify passes when clusters that change on every read (the VSS-store model) are excluded and fails when they are not | `cargo test --release` |
| PBT (`--grow-c`) | `tests/layout_pbt.rs`: on random layouts (GPT slot order ≠ on-disk order, including misaligned partitions) and destination capacities — no overlaps, inside the usable LBA range, on-disk order/size/GUIDs/attributes preserved, C and everything before it unmoved, the rear moved by the same amount (the largest multiple of the alignment unit), identical when the capacities match, refused with an error when it does not fit / C is unknown / the source overlaps. A write→parse of the GPT matches the plan and leaves other bytes unchanged. The hidden-sectors rewrite touches nothing outside 0x1C..0x20 | `cargo test --release` |
| Unit + PBT | `tests/confirm.rs`: deriving and matching the confirmation token (the serial's last 4 digits, or the capacity when there is no serial), refusing on non-interactive stdin or a mismatch, parsing `--yes`/`--log`, showing the storage descriptor and identity, the run-log records and timestamps | `cargo test --release` |
| Mutation | gpt/clone: of 202 mutants, 186 caught, 12 timeouts from infinite loops, 4 unbuildable, **0 missed** | `cargo mutants --file src/gpt.rs --file src/clone.rs`; on the partmove side, `--file src/engine.rs --file src/guid.rs` |
| VHDX (partmove) | `tests/vhdx-test.ps1`: reproduces `C | recovery | D` on a 4 GB VHDX → shrink → slide → extend → hash compare + chkdsk. `-CrashTest` kills midway → resume. `-SectorSize 4096` runs the same test on a 4Kn VHDX (verified on both 512e and 4Kn) | administrator pwsh: `pwsh -File tests\vhdx-test.ps1 [-CrashTest] [-SectorSize 4096] [-Dir <work folder>]` (default `X:\disk-manage-testenv`. Put it off the system disk) |
| VHDX (ssdclone) | `tests/clone-vhdx-test.ps1`: clones partmove's test VHDX (mounted, through VSS) to an empty 5 GB VHDX → detach the source, bring the clone online → hash every file + chkdsk (verified 512e → 512e and 4Kn → 4Kn) | administrator pwsh: `pwsh -File tests\clone-vhdx-test.ps1 [-Dir <work folder>]` (same folder as vhdx-test) |
| VHDX (refusals) | `tests/refuse-vhdx-test.ps1`: an MBR disk, a 512 ↔ 4Kn clone and a dynamic disk are all refused even with `--apply`, and the disk stays untouched (no journal left either) | administrator pwsh: `pwsh -File tests\refuse-vhdx-test.ps1 [-Dir <work folder>]` |
| VHDX (allocate, with a gap) | `tests/alloc-gap-vhdx-test.ps1`: lays out C, recovery, 512 MiB free, D, then runs twice — a 256 MiB the gap covers (only recovery moves, D untouched) and a 512 MiB it does not (D shrunk by 256 MiB). Checks the planned steps, the placement, hashes and chkdsk | administrator pwsh: `pwsh -File tests\alloc-gap-vhdx-test.ps1 [-Dir <work folder>]` |
| VHDX (create/delete/format) | `tests/partops-vhdx-test.ps1`: on a 4 GB VHDX with ESP/MSR/recovery — create → NTFS format → file hash compare → reformat to exFAT → delete while mounted, the `--json` create plan, `--fs none --no-letter`, `--type recovery --offset`, refusing the protected partitions and lifting them with `--force-system` | administrator pwsh: `pwsh -File tests\partops-vhdx-test.ps1 [-Dir <work folder>]` |
| VHDX (attributes) | `tests/attr-vhdx-test.ps1`: on a VHDX with data/MSR/recovery/FAT32/misaligned partitions — dry runs, applies and Windows-side read-backs (Get-Partition / Get-Volume) of `letter`/`label`/`set-type`/`set-attr`/`align-check`, plus the refusals of a protected partition, MOVING, an invalid label, a letter in use, MBR, the system disk and a partition mid-journal | administrator pwsh: `pwsh -File tests\attr-vhdx-test.ps1 [-Dir <work folder>]` |
| VHDX (MBR attributes) | `tests/mbr-attr-vhdx-test.ps1`: on an MBR VHDX with 2 primaries + extended + logicals — `set-type` type-byte rewrites (0x07 → 0x0B and so on) and `set-attr --active` toggling plus the exclusion between primaries, read back with Get-Partition (MbrType/IsActive) and diskpart detail. The refusals — active on the extended container/a logical, 0x00/0x42/extended types, `--active` on a GPT disk, an unchanged value — all leave the disk untouched | administrator pwsh: `pwsh -File tests\mbr-attr-vhdx-test.ps1 [-Dir <work folder>]` |
| VHDX (resize) | `tests/resize-vhdx-test.ps1`: on a 4 GB VHDX `[TC (R:)] [TREC recovery] [TD (S:)] [TFAT fat32]` — shrinks TD and TC → hash compare + chkdsk → extends → hash compare + chkdsk. Confirms the recovery partition (TREC) is refused because Windows cannot shrink it (SizeMin = SizeMax). The refusals — non-NTFS, MSR, extending with no free space right after, shrinking below the bound, non-MiB sizes, bad flags — all leave the disk untouched | administrator pwsh: `pwsh -File tests\resize-vhdx-test.ps1 [-Dir <work folder>]` |
| VHDX (shrink blockers) | `tests/shadows-vhdx-test.ps1`: makes a shadow copy on an NTFS VHDX's volume (Win32_ShadowCopy.Create), checks `partmove shadows` lists it, a `resize` under the bound is refused with a `blocker_shadow` row (with the `shadows_delete` action), `--delete` leaves it on a dry run and removes it with `--apply`, and the row is gone once deleted. The pagefile and hibernation rows change the host itself, so they are checked on VMware | administrator pwsh: `pwsh -File tests\shadows-vhdx-test.ps1 [-Dir <work folder>]` |
| Stateful PBT (convert) | `tests/convert_pbt.rs`: on random MBR disks (primaries + an EBR chain of logicals) and GPT disks, a crash is injected right after every write call (sector-granular torn writes). At every step it checks that, wherever it dies, the disk reads as MBR or GPT and every partition's range and contents are intact, and that one uninterrupted run finishes the conversion (liveness) | `cargo test --release` |
| VHDX (convert) | `tests/convert-vhdx-test.ps1`: on an MBR VHDX with a primary + 2 logicals — records files and hashes → `convert gpt` → hash compare + chkdsk → `convert mbr` (3 parallel → 3 primaries) → hash compare + chkdsk. Then mid-crashes in both directions → detach/reattach shows it still reads → a rerun completes; the system-disk refusal | administrator pwsh: `pwsh -File tests\convert-vhdx-test.ps1 [-SectorSize 4096] [-Dir <work folder>]` |
| VMware (mbr2gpt) | `tests/vmware/mbr2gpt-test.ps1`: on the host, a 32 GB fixed VHD is made as MBR (System Reserved 500 MB active + Windows + recovery 1 GB (0x27) + 8 MB free at the end), Windows 11 is DISM-deployed and made BIOS-booted with `bcdboot /f BIOS` + `bootsect /nt60 /mbr` (targets only the attached VHD's letters so the host's disks are untouched), and booted in VMware (BIOS, SATA). The guest encrypts C: with BitLocker (password protector, no TPM), then the refusals — no `--allow-system-disk`, `--json --apply` without `--yes`, dry run / `--apply` while protection is enabled — each leave the disk MBR → protection suspended → dry run (`/validate` succeeds) → `--apply --yes` → post-verification (positions, ESP, hashes) → power off. The host rewrites the VMX to `firmware = "efi"` and boots; the guest confirms the firmware is UEFI, the disk is GPT, `{current}` is `winload.efi`, the hashes, `Repair-Volume -Scan`, the WinRE and BitLocker states, the `--to mbr` refusal, and recreating the protectors | administrator pwsh: `pwsh -Command "& tests\vmware\mbr2gpt-test.ps1"` (about 90 minutes, `-Dir` default `X:\Virtual Machines\mbr2gpt-test`). The conversion cannot be undone, so a rerun after a fix uses a disk still MBR (make a new one, or a copy right after the build) with `-Stage payload,convert,uefi` |
| PBT (`copy`) | `tests/copy_pbt.rs`: first-fit placement, `--offset`, the size rules (a smaller `--size` refused, a larger one sets the grow flag), refusals (src=dst, BitLocker, MOVING, MSR+`--letter`, no free space); the new entry has a new GUID with the source's type/attributes and no_automount when there is no letter; the step order is "copy → verify → GPT write", and a crash leaves no half-made partition (the commit point is the single GPT write) | `cargo test --release` |
| VHDX (`copy`) | `tests/copy-vhdx-test.ps1`: a partition of an NTFS VHDX with files + hashes is copied same-size to a second VHDX → mounted → hash compare + chkdsk. Then copied with `--size` +1 GiB → new GUID, the extended volume, hash compare + chkdsk. Refusals (src=dst; the no-BitLocker check) also checked | administrator pwsh: `pwsh -File tests\copy-vhdx-test.ps1 [-Dir <work folder>]` |
| VHDX (backup/restore) | `tests/backup-vhdx-test.ps1`: an NTFS VHDX with files, hashes, ADS and a junction → uncompressed and `--compress` backups → `image-info --verify` → `restore --new` into free space on a second VHDX (new GUID, the publish order, hashes + chkdsk) → a `restore --part` overwrite of a bigger existing partition (GPT entry unchanged, NTFS extended, hashes + chkdsk). A 1-byte-corrupted image and output-on-target refuse without writing; the running C: only gets a VSS dry run (`--apply` is never run on disk 0) | administrator pwsh: `pwsh -File tests\backup-vhdx-test.ps1 [-Dir <work folder>]` |
| PBT (wipe/recover) | `tests/wipe_pbt.rs`: the zero-fill covers exactly the given range and never writes outside it (checked on the write record), `--verify` detects a non-zero anywhere, crash-after stops it midway, the system disk is refused regardless of flags. `tests/recover_pbt.rs`: scan positions stay inside free space — MiB boundaries on the fast pass, every sector with deep; detection and confidence of synthetic NTFS/FAT32/exFAT (boot sector, backup, $MFT, label); a damaged geometry never rates high; refusals on overlap, misalignment and a full table | `cargo test --release` |
| VHDX (wipe/recover) | `tests/wipe-recover-vhdx-test.ps1`: on a VHDX with 2 NTFS partitions and files/hashes — one is deleted → recover detects it (both fast and deep, no candidates inside live partitions) → `--apply --pick` recreates the GPT entry with a new GUID → mount → hashes + chkdsk → the other is `wipe --verify --trim`'d → its range is zeros and the recovered side untouched → finally the whole disk is wiped and the table is gone too | administrator pwsh: `pwsh -File tests\wipe-recover-vhdx-test.ps1 [-Dir <work folder>]` |
| VHDX (check) | `tests/check-vhdx-test.ps1`: on an NTFS VHDX — `check` on a healthy volume returns verdict `clean` (exit code 0), `--surface` reads the whole partition and ends with 0 bad, and FAT32, a letterless NTFS and argument combinations (`--surface`+`--repair`, `--apply` alone, `--repair --apply` without `--yes`) are refused | administrator pwsh: `pwsh -File tests\check-vhdx-test.ps1 [-Dir <work folder>]` |
| VHDX (fsconvert) | `tests/fsconvert-vhdx-test.ps1`: files and hashes on a FAT32 + NTFS VHDX — `fsconvert --to ntfs`'s dry run writes nothing; refusals (an NTFS source, no letter, a bad `--to`, no `--yes`) → `--apply --yes` converts FAT32 to NTFS, with the label, every file's hash and chkdsk intact, and the other partition untouched | administrator pwsh: `pwsh -File tests\fsconvert-vhdx-test.ps1 [-Dir <work folder>]` |
| VHDX (recluster) | `tests/recluster-vhdx-test.ps1`: files, hashes, ADS and a junction on a 2-partition NTFS VHDX — refusals (a --stage on the same volume, the same size, files in use) → `recluster 4K→64K` and `64K→4K` with `--apply --yes`, interrupted with `--crash-after` → `resume` completes; fsutil's cluster size, the label, hashes, ADS, the junction and chkdsk are all intact | administrator pwsh: `pwsh -File tests\recluster-vhdx-test.ps1 [-Dir <work folder>]` |
| VHDX (fsconvert NTFS→FAT32) | `tests/fsconvert-ntfs-vhdx-test.ps1`: files, hashes, ADS, a junction, hard links, compressed files, reserved names and Japanese names on a 2-partition NTFS VHDX — refusals (a sparse file over 4 GiB even with --accept-loss, losses without --accept-loss, files in use) → `--to fat32 --stage --accept-loss --apply --yes` interrupted with `--crash-after 2` → `resume` completes; Get-Volume/fsutil show FAT32, the label, letter and all hashes match, the ADS/junction/reserved names are gone as enumerated, chkdsk is clean, the GPT entry unchanged | administrator pwsh: `pwsh -File tests\fsconvert-ntfs-vhdx-test.ps1 [-Dir <work folder>]` |
| VMware boot | `tests/vmware/boot-test.ps1`: a 40 GB disk with a DISM-deployed Windows 11 (ESP, MSR, C, recovery, Data) booted in VMware. The guest itself `ssdclone`s its running system disk to an empty 48 GB disk → power off → the source detached, it boots from the clone alone → inside the guest: the disk GUID, partition layout, file hashes (the 64 MiB written right before the clone, plus a file registered in `FilesNotToSnapshot`), `Repair-Volume -Scan`, WinRE, that no shadow copies carried over, and that a new VSS snapshot can be made on the clone. Right after the clone, `vssadmin list writers` shows every writer Stable / No error. `-GrowC` clones with `--grow-c` and also checks the partitions after C moved exactly 8 GiB toward the end of the disk, the moved NTFS's hidden sectors, WinRE (reagentc / ReAgent.xml / BCD), the recovery partition's `Repair-Volume -Scan`, and `Repair-Volume -Scan` after C was extended to fill the free space | administrator pwsh: `pwsh -File tests\vmware\boot-test.ps1`. After fixing ssdclone, without rebuilding Windows: `pwsh -Command "& tests\vmware\boot-test.ps1 -Stage payload,clone,boot"` (add `-GrowC` to check `--grow-c`. It reaches the guest at the payload stage) |
| PBT (PreOS) | `tests/preos_pbt.rs`: a state machine that runs the queue, cutting power at random points and resuming. At any point, everything outside the written ranges (including the partition holding the queue) is unchanged; the journal always reads signed, belongs to the same queue and has its progress on piece boundaries; partitions never overlap and anything not MOVING keeps its original contents; when it finishes, the destination holds the source's contents. A tampered queue/journal is refused without touching the disk. A composite queue (shrink + move + extend, the same shape as allocate --preos) goes through the same state machine's crash/resume checks. Also that the queue/journal's placement (`pick`) never overlaps the written ranges, and the queue's text-format round-trip | `cargo test --release` |
| VMware (PreOS) | `tests/vmware/preos-test.ps1`: boots a DISM-deployed Windows 11 in VMware; the guest reserves `move --preos` of the Data partition → reboot → the WinRE-derived image runs and returns to Windows → the placement, hashes, `preos --status` and the image (`preos.wim`) being gone after success are checked (at every completion below). Next: reserve → reboot → the host cuts power mid-copy → PreOS has re-armed itself so it resumes in PreOS as is and completes (`boot 2/3: armed`), hashes match (if it fell before PreOS started: `interrupted` → `--rearm`). Then: reserve → on each PreOS boot, power is cut mid-copy (detected when the restarted VM process's read total passes the image's read size `-KillReadGateMB`, stays nearly flat for `-KillQuietSec` seconds (during the WinPE boot), then reads `-KillCopyMB` more. The copy reads each chunk before writing it, so the read total does not lag the guest's progress. VMware's write total grows 2-10× behind the guest's copy, so it is not used) 3 times → the 3rd boot does not re-arm and Windows starts `interrupted` → `--cancel` refused → `--rearm` (the count back to 1) → completes, hashes match. Reserve → `--cancel` removes the bootsequence too. For `allocate --preos`: after confirming that a plan moving the running WinRE is refused, two partitions (StagE/StagF) are made in the tail free space and `--from StagF --to Data` reserved → reboot → the image runs shrink + 2 moves + extend in one queue → each partition's position/length/file hashes/`Repair-Volume -Scan` checked (`-Stage calloc`). Finally the running C: itself: files are written to C:, a 512 MiB online shrink → a `+256M` move of C: reserved → reboot → Windows boots from the moved C:, and position/hashes/`Repair-Volume -Scan`/WinRE (Enabled)/BCD (`partition=C:`) are checked, then it is extended into the free space behind and re-scanned. Then a second C: move is reserved (the image outside C:) and power is cut mid-copy on each of 3 PreOS boots → the 3rd does not re-arm, but with the pinned boot default the 4th is PreOS too → completes → the default is confirmed back (`cfall`). `-Stage hiber` (#99): fake hibernation images (`HIBR`) are placed on the reserving Windows' C: and Data in turn and rebooted, checking that PreOS writes nothing and returns (the queue folder, logs and Data's position unchanged) → removed → `--rearm` → completes. If the VM can hibernate: fast startup is enabled and it shuts down (`shutdown /s /hybrid`) → the host powers it on → the resumed Windows (Kernel-Boot 27, boot type 0x1) shows nothing was written → a reboot completes. Finally a partition is made at the destination after the reservation, and PreOS is confirmed to fail without moving anything. So a host memory shortage cannot stop it mid-run, it does not start while `cargo mutants` or another VM is running or while free memory is under `-MemMB` + 2 GB, and it logs the lowest free memory during the run. The data files are content recomputed from position (`preos-data.cs`), so on a mismatch it shows the corrupted sectors and where their contents came from | administrator pwsh: `pwsh -File tests\vmware\preos-test.ps1`. After a fix: `pwsh -Command "& tests\vmware\preos-test.ps1 -Stage payload,queue-run,crash,bootlimit,cancel,cmove,cfall"` (payload restarts from the given first stage. For C: only, `-Stage payload,cmove`. `-KillAfterSec` sets when the power is cut, `-MemMB` the VM's memory) |
| PBT (media) | `tests/media_pbt.rs`: under random volume/folder conditions — no plan is made for targets that must be refused (non-FAT32, on the system disk, queue-holding, not enough room, existing files); every write a plan makes stays inside the 4 media paths and their `.tmp`; every generated bcdedit argument list starts with `/store <temp path>` and contains neither `{current}` nor `{default}`; the PreOS injection set stays byte-identical across the refactor | `cargo test --release` |
| VHDX (media) | `tests/media-vhdx-test.ps1`: `media --to` onto a FAT32-volume 2 GB VHDX → the 4 files and the BCD contents (a ramdisk entry in `bcdedit /store ... /enum all`) checked → the refusals of NTFS, a too-small volume and existing files (without `--overwrite`) → `--dir` creation and refusals | administrator pwsh: `pwsh -File tests\media-vhdx-test.ps1 [-Dir <work folder>]` |
| VMware (media) | `tests/vmware/media-test.ps1`: the media-written VHD is made a UEFI VM's only boot disk and booted → the WinPE shell starts and `partmove disks` / `partmove list 0` / ssdclone run from PATH inside the image (the media is made with `PARTMOVE_MEDIA_TEST_HOOK=1`; at boot, `media-test.cmd` on the media writes the results to `media-test.log` and powers off — WinRE has no serial-port driver. The host reads the VHD read-only afterwards) (the injected exe is a static-CRT build. The script makes it under `target\guest`) | administrator pwsh: `pwsh -File tests\vmware\media-test.ps1` (can be split with `-Stage media,boot`) |
| VSS (host) | `examples/vss_probe.rs`: puts the given volumes into one snapshot set, shows the writers' states, and reads the bitmap and boot sectors off the snapshot device (compared with the live volumes). `--file` checks whether a file is in the snapshot, `--autorecovery` compares with auto-recovery on. Killing it during `--hold` shows VSS deleting the snapshot | as administrator: `cargo run --release --example vss_probe -- X: [<volume>...] [--autorecovery] [--file <path>] [--hold <seconds>]` |

`src/win.rs` and `src/vss.rs` (the Win32 / COM calls) are verified only through the VHDX / VMware / host VSS tests.

## Recorded results

VMware test results (2026-10-25, Windows 11 Enterprise evaluation 26300, VMware 15.5.7): PASS. Cloning
15 GiB took 17 minutes (virtual disk to virtual disk on HDD, read-back verification included). The clone
put 3 NTFS volumes into one snapshot set, and all 10 writers finished Stable / No error.
Booting from the clone alone → 9 hashes match (including the 64 MiB written right before the clone and a
file registered in `FilesNotToSnapshot`), C/Data both NoErrorsFound, WinRE enabled, the disk GUID and
every partition's position/GUID match, a new snapshot can be made on the clone.
The unexpected-shutdown records (41/6008) left behind are as expected for a crash-consistent clone. On the
first run, the Data volume's verify failed in the VSS store's region — that is what prompted the
exclusions of the VSS store and friends.

On the host side it was verified with `examples/vss_probe.rs`: every writer came back no error, both with
X: (a real HDD) alone and with a VHDX's 2 volumes in one set. The NTFS bitmap and boot sectors read off
the snapshot device, and writes made after the snapshot are invisible on the snapshot side (the
point-in-time freeze confirmed). Even when the process is killed, VSS deletes the snapshot a few minutes
later. Note that mixing a real volume and volumes on a VHDX (nested volumes) in one set is refused by
Windows with `VSS_E_NESTED_VOLUME_LIMIT`. ssdclone puts only same-disk volumes in a set, so it never hits
that limit.

`--decrypt` results (same day, VMware, `-BitLocker data` and `-BitLocker os`): PASS.
`-BitLocker data` encrypts the Data volume and `-BitLocker os` the Data + OS volumes used-space-only
(Data with a recovery password, C: password-protected + a policy change since there is no TPM, XtsAes256),
and the still-encrypted disks were cloned → booted from the clone alone → 8 hashes match, C/Data both
NoErrorsFound, both volumes mount unlocked as is and are FullyDecrypted, and re-enabling BitLocker on the
clone succeeds. The source volume's tail (the FVE metadata area) is zero-filled and the backup boot sector
is written back in place. Cloning and read-back verification of an encrypted OS volume is slower by what
BitLocker decryption costs (about 40 minutes in this environment).

`allocate` under dual boot (2026-10-25, `tests/vmware/dualboot-test.ps1`): PASS. On the same layout as the
user's environment — `MSR | EFI | C: Win11 | recovery | D: second Windows | recovery` (SATA, UEFI, GPT,
110 GB) — 30 GiB was moved D: → C: from the running Windows 11, through both the CLI and the real GUI
(driven over WebView2's CDP). With no Windows 7 media available, the second Windows is a Windows 10
evaluation. While D: held a pagefile the pre-check refused; C: 40 → 70 GiB; 235 hashes match; both volumes
NoErrorsFound; WinRE enabled at the moved location; Windows 10 boots from the moved D: and its partition
GUID is unchanged. The BCD points at partitions by GUID, so it needed no fixing.
This test found a bug — after moving a recovery partition, `reagentc /enable` failed (ReAgent.xml held the
old offset) — and it was fixed to run `reagentc /setreimage` first. The failed run completed with
`partmove resume`.

Re-enabling WinRE (2026-10-26, `-Stage winre`): PASS. A WinRE put there by Windows setup has its image
returned to `C:\Windows\System32\Recovery` by `reagentc /disable`, leaving the recovery partition empty.
v0.3.2 `/setreimage`d there and stopped with "no valid image was found at the given path" (hit on a
physical machine, journal done=4). A plain `/enable` cannot be relied on either: it places the image on
C: itself when C: has room, and when another recovery partition holds an old WinRE it picks that up and
fails with 0x64e. From v0.3.3 it re-copies the image into the moved recovery partition, then runs
`/setreimage` + `/enable`, and only deletes the System32 copy after confirming it is enabled. On the VM,
v0.3.2's failure was reproduced, and v0.3.3's `resume` was confirmed to enable WinRE at the moved
location, extend C:, and stay enabled across a reboot.

System-disk GPT conversion (2026-11-03, `tests/vmware/mbr2gpt-test.ps1`, Windows 11 Enterprise evaluation
26300): PASS. On a BIOS-booted 32 GiB MBR disk (`System Reserved 500 MiB (active) | C: | recovery 1 GiB
(0x27)`, SATA), starting with C: encrypted by BitLocker (password protector). Without
`--allow-system-disk`, `--json --apply` without `--yes`, and the dry run and `--apply` while protection is
enabled were all refused, the disk staying MBR. With protection suspended the dry run passed with warnings
(BitLocker suspended, fast startup, firmware switch) and `mbr2gpt /validate` succeeded. `--apply --yes`
finished mbr2gpt in 23 seconds, and partmove's re-read confirmed C: shrank by exactly 100 MiB
(104,857,600 bytes) with the ESP right after it, the 3 partitions' starts unchanged, recovery still
recovery type + attributes. With the VMX rewritten to `firmware = "efi"` it booted: `{current}` is
`winload.efi`, test-data hashes match, `Repair-Volume -Scan` NoErrorsFound, C: FullyEncrypted (protection
still suspended), WinRE enabled at the new number (partition4), `--to mbr` refused. The protectors could
be deleted and recreated (password + recovery password). The old System Reserved became basic data and got
drive letter D: on the first UEFI boot (removable with `partmove letter` as guided).

Scheduled backups (2026-11-04, `tests/vmware/schedule-test.ps1`, Windows 11 Enterprise evaluation 26300):
PASS. The guest script runs as SYSTEM. `add` from an exe outside the install, and `add` with a destination
on the source partition, an existing Users-writable folder or a junction were refused and nothing was
created. `add` from the Program Files exe made the task (SYSTEM, IgnoreNew) and a destination limited to
SYSTEM/Administrators, owned by BA. The task started as SYSTEM on the scheduled minute and wrote a full
(1.6 GB); `/Run` made an incremental, and the next `/Run` a new full plus deletion of the old chain.
Unrelated files, damaged files and a Users-writable valid image were left alone. `restore --new`'s hashes
matched, and the prefix-matching different definition `data-x` did not collide. Giving Users write access
on the definitions folder or the destination made the run refuse with a reason. With a definition whose
destination is a VHD (V:), a byte-level copy of that VHD (appearing on V: with the same volume GUID) with
its key swapped, the same with the key deleted, and a different volume landing on the same V: were all
refused without writing anything.

Physical machine (2026-10-26): done. On a SATA SSD 480 GB system disk (UEFI, GPT,
`MSR | EFI | C: Win11 | recovery | D: | recovery`), 19 GiB was moved D: → C: from the running Windows 11
with the GUI's "Extend C:".
1. A pagefile on D: made the pre-check stop it, so the GUI's "Move the pagefile" → reboot moved it to C:.
2. The v0.3.2 run finished moving D: (162 GiB) and the recovery partition (about 27 minutes), then stopped
   failing to re-enable WinRE (the bug above). At that point data and boot were unaffected. WinRE was
   disabled and 19 GiB of unallocated space was left behind C:.
3. With v0.3.3 installed, the GUI's "Resume" finished the remaining 2 steps in 22 seconds. C: 263.5 →
   282.5 GiB (the GUI shows decimal GB: 283 → 303 GB). WinRE enabled on the moved recovery partition, the
   System32 image deleted, the journal gone.
4. Then the v0.3.3 CLI (`partmove allocate 0 --from 5 --to 3 --size 20G --allow-system-disk --apply`)
   moved another 20 GiB. Done in 1712 seconds. C: 282.5 → 302.5 GiB, D: 162.4 → 142.4 GiB, WinRE enabled
   at the moved location, `Repair-Volume -Scan` NoErrorsFound on C: and D:. The log is in "Example: extending C: by another
   20 GiB from the command line".
5. Across the 2 moves, D: ended up 39 GiB behind its original position, but the Windows 7 on D: booted as
   is from the boot menu. The BCD points at partitions by GUID and partmove moves without changing GUIDs,
   so no fix was needed.

Physical machine USB (2026-10-26): PASS. A 32 GB SDHC card in a USB card reader (Generic- Multi-Card,
removable).
1. `move` to the still-MBR card and `allocate` to the HDD (X:) refuse with "MBR disks are not supported";
   making the card `ssdclone`'s destination refuses with "wipe it first" — confirmed nothing is written.
2. After diskpart `clean` + `convert gpt` (on removable media `Clear-Disk` / `Set-Disk` are Not
   Supported), `TC 8 GiB | recovery type 600 MiB | (2 GiB free) | TD 12 GiB` was made and 278 random
   files written, hashes recorded.
3. `partmove move 2 3 --by +2G --apply`: 2769 seconds (about 4.4 MiB/s, the card's write speed). 278/278
   hashes match, chkdsk clean.
4. `partmove allocate 2 --from 3 --to 1 --size 1G --apply` (shrink TD → TD and recovery slide right →
   extend TC): 2553 seconds. 278/278 hashes match, chkdsk clean, TC 8 → 9 GiB, TD 12 → 11 GiB.
5. VSS cannot be used on removable media, so `Repair-Volume -Scan` fails with "A snapshot error occurred".
   Verification used read-only `chkdsk`.
6. `ssdclone clone <VHDX> 2 --apply` (a 4 GiB `MSR | C | recovery | D`, still mounted, cloned to the card
   through VSS): 125 seconds, read-back verification included. With the source detached the card stayed
   OfflineReason=Collision; diskpart `online disk` failed on removable media but
   `Set-Disk -IsOffline $false` brought it online. Hashes match, chkdsk clean on all 3 volumes.
   `--grow-c` refuses when the clone source is not the running Windows (as designed; nothing written).
7. Finally the card was put back as it was (MBR, one NTFS).
Improvements this test found: it slides without using the existing gap (#30), it copies even the free space (#31),
and the transfer-speed display is too low on the 2nd and later moves (fixed in #32).

VMware test prerequisites: VMware Workstation 15.5 or later (runs through WHP on a Hyper-V-enabled host),
a Windows 11 evaluation ISO (`-Iso`), about 60 GB in `-Dir` (default `X:\Virtual Machines\ssdclone-test`).
Windows 11's TPM/Secure Boot requirements do not apply to a DISM deployment.

CI (GitHub Actions) was dropped (#59). Checks and releases are one command each, locally:
- `pwsh -File scripts\check.ps1`: the pre-merge checks. `cargo test --release` and `cargo clippy` (zero
  warnings) for the core and the GUI, plus TLC on every configuration. For the Bug* configurations it
  checks not the exit code but that the aimed invariant (SourceIntact / MountableIsWhole and so on) is
  violated. Prints a results table at the end
- `pwsh -File scripts\release.ps1 [-Publish -Notes <notes.md>]`: builds origin/main in a clean worktree
  under a temporary folder. check.ps1, a static-CRT build, runtime-DLL checks, zip, the installer,
  SHA256SUMS.txt, the signed `release-manifest-v2.txt` / `.sig` for the update check. `-Publish`
  checks that the release number (`gui/update-signing/release-sequence.txt`) is above the newest
  published one, tags it, creates the GitHub release as a draft and publishes it as Latest once
  every file is up
- `pwsh -File scripts\update-key.ps1 -New | -Show | -Export <file> | -Import <file>` (`-Standby` for
  the standby key): the update manifest signing keys (ECDSA P-256: `active` signs, `standby` is
  there in case it is lost). The private keys are DPAPI-protected under
  `%LOCALAPPDATA%\disk-manage-release\` and never in the repository; the public keys are in
  `gui/update-signing/public-keys-v1.txt`, built into the GUI. Keep a password-protected backup of
  both made with `-Export`

The VHDX / VMware tests need administrator rights and virtual disks, so they are not in check.ps1.

# Layout

```
src/
  lib.rs, engine.rs, guid.rs   partmove's core (Win32-free. Tested on an in-memory disk)
  gpt.rs, clone.rs             GPT parse/build, NTFS bitmap→ranges, range copy + verify
  ntfs.rs                      the NTFS $Bitmap from a locked, dismounted volume's raw sectors (Win32-free)
  ntfsmap.rs                   the whole-volume NTFS map and its consistency/quiescence checks (Win32-free)
  shrink.rs                    the offline NTFS shrink planner (Win32-free)
  shrinkrun.rs                 the offline NTFS shrink engine (Win32-free)
  layout.rs                    the ssdclone --grow-c placement plan, the NTFS hidden-sectors rewrite
  support.rs                   which disks are accepted (basic GPT only, same sector size for a clone. Win32-free)
  bitlocker.rs                 BitLocker volume detection, the steps shown on a refusal
  confirm.rs, runlog.rs        the destination confirmation prompt before --apply, and the run log
  deadline.rs                  bounded waits for operations that can hang (Win32-free)
  diag.rs                      the diag bundle's contents and redaction (Win32-free)
  lang.rs                      display-language selection (ja/en. Win32-free)
  win.rs                       Win32 (disk/volume IOCTLs, privileges)
  vss.rs                       the VSS requester (IVssBackupComponents: snapshot sets, writers)
  alloc.rs                     partmove allocate's composite step plan, journal and resume
  preos.rs                     the PreOS signed queue, result, re-arming and composite runner (Win32-free)
  media.rs                     the WinPE media tree, refusal rules and bcdedit/oscdimg arguments (Win32-free)
  partops.rs                   create/delete/format planning (free-space search, GPT entry, protection refusals. Win32-free)
  copy.rs                      copy planning (placement, size rules, refusals, publish after verify. Win32-free)
  recover.rs                   deleted-partition candidate detection, validation and restore checks (Win32-free)
  wipe.rs                      wipe's zero-fill, read-back verify and whole-disk refusals (Win32-free)
  check.rs                     check's refusal rules, exit codes and read-only surface scan (Win32-free)
  fmove.rs                     split/merge's file move (copy → SHA-256 compare → final name → delete the source. Win32-free)
  splitmerge.rs                split/merge's plan, journal, step running and resume (Win32-free)
  recluster.rs                 recluster's staging, reformat and move-back plan (Win32-free)
  fsconvert.rs                 fsconvert's conversion plans, loss classification and refusal rules (Win32-free)
  image.rs                     the .pmimg format, verification, incremental chains and restore planning (Win32-free)
  schedule.rs                  schedule definitions, task XML, chain building and retention (Win32-free)
  winfs.rs                     fmove's Win32 side (BackupRead/BackupWrite, links, in-use-file detection)
  resize.rs                    resize planning (direction, extend bound, the refusals. Win32-free)
  blockers.rs                  diagnosing what blocks an online shrink, with remedies (Win32-free)
  convert.rs                   MBR ⇔ GPT conversion parsing (including the EBR chain), type maps, refusal rules, the crash-safe write order (Win32-free)
  sysconvert.rs                system-disk MBR→GPT prechecks and post-verification (via mbr2gpt. Win32-free)
  fmt.rs                       the fmifs.dll FormatEx binding (the format itself. format.com/diskpart are not used)
  attr.rs                      letter/label/set-type/set-attr/align-check validation and refusal rules (Win32-free)
  json.rs                      --json event output (docs/json-protocol.md)
  pagefile.rs                  detecting the pagefile settings (PagingFiles) and what partmove pagefile --off changes
  main.rs                      the partmove CLI
  bin/ssdclone.rs              the ssdclone CLI
gui/                           disk-manage-gui (Tauri v2. gui/ui/ is plain HTML/CSS/JS, calls the CLI with --json)
  src/update.rs                the newer-version check and update (fetch the signed manifest, verify it with CNG, compare, verify and start the installer)
  update-signing/              the update manifest's public keys (public-keys-v1.txt) and release number (release-sequence.txt), built into the GUI
installer/                     the Inno Setup installer (setup.iss, wizard images). Built by scripts/build-installer.ps1
examples/vss_probe.rs          for checking the VSS requester on the host
spec/                          the TLA+ specs and TLC configurations
tests/                         PBT (Rust) and the VHDX / VMware integration tests (PowerShell)
```

# Contributions welcome

Bug reports, feature requests and pull requests are welcome. Japanese or English is fine.

- **Bug reports:** [Issues](../../issues). Running `partmove diag` as administrator
  (in the GUI, "Create diagnostics file" on the log screen) and attaching the zip
  makes the cause much easier to track down (serial numbers, user names and the
  computer name are masked; the contents are under "Diagnostics" above).
  A screenshot too if it is the GUI.
- **Physical-machine results:** there is still little track record on physical
  disks, so reports of successes and failures both help (the disk types, the
  partition layout, the features used, how long they took).
- **Pull requests:** small fixes as they are; for big changes, discuss the
  approach in an issue first. Please state that `cargo test --release` passes,
  and if you changed anything that writes to a disk, that you verified it with
  the VHDX / VMware tests ("Verification" above).
- **Help wanted:** the features listed under "Not yet possible" (boot-time run
  for things other than move/allocate and so on), reports of a system-disk GPT
  conversion (`convert --allow-system-disk`) on a BIOS/MBR physical machine,
  code signing ([#8](../../issues/8)),
  verification on Windows 10, NVMe (RST / VMD) and physical 4Kn disks, and
  improvements to the English README ([README.en.md](README.en.md)) and the
  English UI wording.

# License

You may use it under either of:

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE) or <https://www.apache.org/licenses/LICENSE-2.0>)
- MIT License ([LICENSE-MIT](LICENSE-MIT) or <https://opensource.org/licenses/MIT>)

Unless you explicitly state otherwise, any contribution you intentionally submit for inclusion in this
project is provided under the above dual license without additional terms or conditions, as defined by the
Apache-2.0 license.






