# Physical-machine beta: verifying boot-time run (PreOS) and the WinPE media on real hardware (#57)

日本語: [physical-beta.md](physical-beta.md)

The continuation of #1 (verifying partmove / ssdclone on physical disks). Checks boot-time
run (`move --preos` and `allocate --preos`) and `partmove media`'s WinPE boot media on
physical machines, which have differences VMware does not show (vendor-specific firmware,
Secure Boot, OEM recovery partitions, NVMe / Intel RST / VMD).

## Goal and completion criteria

All items in "Test procedure per machine" below pass on about 10 machines, including at
least one PC it does not matter if it breaks. Problems found go into individual issues
with reproduction steps and logs attached.

## How to pick the test machines

- **Required**: at least one PC whose contents may be lost (worst case is reinstalling
  the OS).
- **Recommended**: prefer reused or dedicated test PCs. Leave the main machine for last.
- Out of scope: BIOS/MBR boot, ARM64, older than Windows 10 (UEFI and x64 only).

## Coverage matrix

For each machine record the following attributes. Do not try to cover every combination;
pick a good spread of "axes that could differ from a VM".

| Axis | Values | Why it matters |
|---|---|---|
| Vendor | self-built / DELL / HP / Lenovo / NEC etc. | Firmware differences (how bootsequence is handled, reordering of boot entries) |
| UEFI | version, Secure Boot on/off | The media uses Microsoft's signed `bootmgfw.efi`, so it should boot with Secure Boot still enabled. BIOS-family bugs (ignoring bootsequence) only show up on real hardware |
| Disk connection | SATA AHCI / NVMe / Intel RST / VMD | Does the WinPE (WinRE-derived) image have a driver for that connection. VMD is the typical case where it misses: if the disk is invisible, the media needs the Windows driver added. An RST/VMD basic GPT disk is not refused by the tool, so enumeration and execution succeeding is itself a check (a failure still counts as a per-model record) |
| Where WinRE lives | a Windows Setup recovery partition / OEM recovery / `reagentc /info` showing Disabled | Changes where the PreOS image gets staged. OEM images can be old or customized. Even with Disabled, if `C:\Windows\System32\Recovery\Winre.wim` exists it is staged from there — only when that file is missing too should the ADK guidance appear |
| Windows | 10 / 11, edition, version | Generation differences in BCD and reagentc |
| Boot drive | directly attached internal SSD / USB / eMMC | External paths may be enumerated differently in PreOS |
| BitLocker | none / TPM / password | A boot-time run of an encrypted C: assumes protection is suspended (procedure B). There are sealing differences only a real TPM shows |
| Storage layout | basic GPT only | MBR, LDM and Storage Spaces should be refused — record how the refusal presents too |

Example combination (10 machines):
a self-built SATA without Secure Boot (Win10), an NVMe+SB DELL (Win11, TPM-BDE), an
NVMe+SB Lenovo (Win11), an HP in VMD mode (Win11), an NEC with OEM recovery (Win11), a
USB-SSD boot, one with WinRE Disabled, one with password-protected BDE, and 2 more
varied machines at hand.

## Preparation (common to all machines)

1. **A full backup**. Take an image of the whole disk (Windows Backup, Macrium Reflect
   and so on). `partmove backup` only saves the used region of one NTFS partition and
   **cannot** be used to restore a whole disk including GPT, ESP, MSR and the recovery
   partition. Before a test that could destroy C:, make sure you know the bare-metal
   restore procedure.
2. **Save the BitLocker recovery keys**. `manage-bde -protectors -get C:` (and the other
   volumes). On paper or another device — not on the test PC itself.
3. **A recovery drive / install media** (for the worst-case reinstall).
4. **Make the WinPE media**: format a USB stick as FAT32 yourself, then
   `partmove media --to E: --apply`. Always make it before the test that moves C:
   (README "before moving C:").
5. **Room for the PreOS image**: recovery partitions are often barely bigger than
   winre.wim. Keep about 1 GB free on a data partition
   (that is the remedy if the `no room for the PreOS image outside` warning appears).
6. The tool set on USB: `partmove.exe`, `ssdclone.exe` (the build under test), this
   procedure, the hash-recording script.
7. **A recording sheet**: the combination table per machine plus a result column per
   procedure.

## Deciding the values that go into commands (do every time)

- Where a procedure says `<disk>` read it as the actual disk number.
  Take the target volume's DiskNumber with `Get-Partition -DriveLetter C` (or D) and
  check the model and connection with `Get-Disk` before using it. On USB-booted or
  multi-controller machines the disk holding Windows is not necessarily 0. Inside
  WinPE, likewise pick it by content from the `partmove disks` list.
- On a typical single-disk PC the target disk is the running Windows' disk, so
  move/resize/allocate need `--allow-system-disk` (forgot it and you are refused before
  the plan — record that check too).
- Hash recording: write `Get-ChildItem <dir> -Recurse -File | Get-FileHash` to a CSV on
  separate media.

## Test procedure per machine

Before and after each step, record `partmove preos --status` and the layout
(`partmove list <disk>` / `Get-Partition`).

### A. Boot-time run of a data partition

1. Put verification files on a data partition (D: and so on) and record their hashes.
2. **Make at least 256 MiB of contiguous free space right after the target partition**
   (a `+256M` move goes immediately behind the current position, so if another
   partition sits right after it, the plan is refused). If there is none, shrink the
   target or a later one with `resize` first.
3. Reserve with `partmove move <disk> <N> --by +256M --preos --apply --allow-system-disk`
   → **restart** (not shut down.
   With fast startup enabled, a shut down hibernates and PreOS writes nothing).
4. When it is back, check the result with `preos --status`, compare the position and
   hashes, and `Repair-Volume -DriveLetter D -Scan` should be NoErrorsFound.
5. Also reserve only and `preos --cancel` → confirm the bootsequence disappears too.

### B. Boot-time run of C: (with the WinPE media inserted)

1. Verification files + hashes on C:.
2. **Make free space right after C:**: on most OEM layouts a recovery or other
   partition sits right after C:, so a `+256M` has no destination as is.
   `partmove resize <disk> <C> --by -512M --apply --allow-system-disk` shrinks it by
   512 MiB and leaves free space right after (the same preparation as the VMware
   procedure).
3. On a machine with BitLocker:
   - Suspend protection with `manage-bde -protectors -disable C: -RebootCount 2`
     (with it enabled the reservation is refused and guidance appears — record that
     check too).
   - **Turn off hibernation**: `partmove hibernate --off --apply`.
     A hibernated state of an encrypted system volume is unreadable from the PreOS
     side, so the reservation is refused as is. When every test is done, put it back
     with `powercfg /h on` from an elevated prompt.
4. `partmove move <disk> <C:'s number> --by +256M --preos --apply --allow-system-disk`.
5. Restart → Windows boots from the moved C: → check the position, hashes,
   `Repair-Volume`, `reagentc /info` (WinRE still enabled) and
   `bcdedit /enum {current}` (partition=C:).
6. Extend into the free space left behind with
   `partmove resize <disk> <C> --by "+256M" --apply --allow-system-disk` and re-scan
   (is the grown region's NTFS correct).

### C. Power loss mid-run → automatic resume

Make the move include a few GB of files so the copy actually starts.

1. **For a data partition**: hold the power button while PreOS is copying.
   On the next power-on PreOS has re-armed itself (`armed` in `run.log`), so it
   resumes from there and should complete. Cut the power 3 times in a row and the
   3rd does not re-arm, so Windows starts `interrupted` → a move is in flight so
   `--cancel` is refused → `--rearm` completes it.
2. **For C:**: Windows cannot boot from a half-moved C:, so there is no "fall back to
   Windows on the 3rd and `--rearm`" path. While C: is moving, `{bootmgr}`'s default
   is pinned to the PreOS side, so past the boot-count limit the next power-on still
   lands in PreOS and it completes from there (the pinning is released at completion.
   Check it went back with `bcdedit`). If the pinning failed
   (`not pinning` in `run.log`), continue with `partmove preos-run` from the WinPE
   media — try it with the media inserted.
3. Either way, compare the position and hashes when it is back.

### D. Booting from the media and `preos-run`

1. First reserve a small move of a data partition and **do not restart**
   (leaving the queue in place).
2. Pick the prepared USB stick in the firmware's boot menu and boot
   (Secure Boot stays enabled — `bootmgfw.efi` should be Microsoft-signed).
3. At the WinPE command prompt, `partmove disks` and `partmove list <disk>` work
   (this doubles as the check for a driver of that connection: if the disk is
   invisible, record it).
4. Run the reserved queue with `partmove preos-run` → confirm it completes.
   This is the main point of this test (how to recover when Windows does not start).

### E. `allocate --preos` (on any machine)

1. Make two small NTFS partitions (StagE/StagF and so on) in the tail free space.
2. Reserve with
   `partmove allocate <disk> --from <StagF> --to <Data> --size <n> --preos --apply`
   → the donor shrink runs online on the host while reserving → restart → the image runs
   the 2 moves + extend in one queue.
3. Check each partition's position, length, file hashes and `Repair-Volume`.

### F. (carried over from #1, on any machine)

- **partmove**: unplug a USB-cased source mid-move / cut the power →
  plug it back and `partmove resume --journal <journal> --apply` → completes, data
  identical.
- **ssdclone**: the physical system disk → an SSD in a USB case → swap and boot
  (with a full backup taken and the owner's consent).
  It refuses if the destination disk still has partitions, so check the destination
  with `Get-Disk` first, then run diskpart's `select disk` → `clean`
  (everything on it is erased — be careful not to pick the wrong destination).
- **ssdclone**: does it boot after a swap that changes the connection, SATA → NVMe
  and so on.
- **After cloning a data disk**: whether the destination stays
  `OfflineReason=Collision`, and whether the `Set-Disk -IsOffline $false` guidance
  appears.

## What to do when it fails (a quick reference)

| Situation | First thing to do |
|---|---|
| Windows boots normally after the restart and nothing happened | `preos --status`. If it says "reserved, used but not run" it is the hibernation refusal: turn off fast startup or redo it with "restart" → `--rearm` |
| `interrupted` / failed midway | Read the reason in `preos --status`. Fix it if you can and `--rearm`. While a move is in flight `--cancel` cannot be used |
| Windows does not start (mid C: move) | Boot the media → continue with `partmove preos-run`. If `not pinning` is in run.log the media is required |
| The disk is invisible in `preos-run` | The WinRE has no driver for that connection (VMD and so on). Add the Windows inf to the media and retry, or file an issue as a missing driver |
| The media itself does not boot | Turn Secure Boot off and retry (if it boots, record it as a firmware difference). If that still fails, burn the ISO version with another tool |
| Refused because the layout differs from the reservation | Proof the partition layout changed after the reservation. `--cancel` and plan again (a refusal on the safe side) |

## Collecting the logs

Save the following per machine and per step (tag them with just the machine's
identifier):

- `%ProgramData%\disk-manage\logs\partmove.log` (the host side)
- `run.log` on the PreOS queue (on the ESP and so on, `\disk-manage\preos\run.log` —
  `partmove diag` collects it all together)
- `partmove diag --out <zip>` on both failure and success (contains the BCD, the
  queue and the layout. Serial numbers and the computer name are masked by diag)
- Photos of the screen (PreOS/WinPE can show things that leave no file)

Check by eye that no serial number or user name remains in what you collected before
recording it (diag masks them, but logs taken by hand are raw).

## Recording the results

- Keep the recording sheet's combination table plus ok/reproduction-steps per
  procedure.
- For a machine that passed, update the **Physical** column of the verification table
  in the README
  (e.g. write the machine count and configuration on the rows "Boot-time run (data
  partition)", "Moving C: itself at boot time" and "WinPE boot media". Do not touch
  the VMware column).
- Problems found go into individual issues. Anything left unexplained stays
  "not verified" — do not exaggerate it in the README.
