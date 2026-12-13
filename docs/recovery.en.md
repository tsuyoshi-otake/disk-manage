# When an operation stops or fails

日本語: [recovery.md](recovery.md)

What to do after a power loss, an error or a killed process, by symptom. The full description of
each command is in the [Japanese README](../README.md); [README.en.md](../README.en.md) is the
English overview.

## First: what not to do

A disk that stopped mid-operation is in an in-between state, but one the tools can continue
from. These actions take that away:

- **Do not delete or edit the journal (`partmove.journal`).** It is the only record of how far
  the copy got. `ntfs-shrink` also needs the `<journal>.plan` next to it (for example
  `partmove.journal.plan`); resume fails without it. Do not touch the `--stage` folder of
  `recluster` / `fsconvert --to fat32` either: mid-run, some files exist only there.
- **Do not format, delete or initialise a partition that disappeared.** A partition being moved
  is retyped to a dedicated type (`MOVING`) and its boot sectors are masked, so that Windows
  does not mount it. The drive vanishes from Explorer and Disk Management shows a partition of
  unknown type. The data is still there.
- **Do not run chkdsk, another partition manager or a recovery tool on it.**
- **Do not start another partmove operation on the same disk.** Finish the stopped one first.

## 1. Stopped while Windows was running (journaled operations)

Applies to: `move`, `allocate` (Extend C:), `split`, `merge`, `recluster`,
`fsconvert --to fat32`, `ntfs-shrink`

**GUI:** open disk-manage and use "Resume interrupted work" in the left navigation. This resumes
only work started from the GUI (`%ProgramData%\disk-manage\partmove.journal`). Resume a job started
from the CLI with the CLI below.

**CLI:** in a terminal opened as administrator, look first (no `--apply`), then run.

```
partmove resume --journal <journal>                                  # shows what would resume
partmove resume --journal <journal> --apply [--allow-system-disk]    # continues
```

- Where the journal is:
  - CLI with `--journal`: that file.
  - CLI without it: `partmove.journal` in **the folder the command was started from** (run
    `partmove resume` from the same folder and `--journal` is not needed).
  - Started from the GUI: `%ProgramData%\disk-manage\partmove.journal`.
- The disk that holds Windows needs `--allow-system-disk`.
- Resume checks the journal against the disk as it is now (disk GUID, partition GUID, position,
  length, type) and refuses, writing nothing, when they disagree. If it refuses, leave the
  journal and the disk alone and [report it](#reporting).
- `split`, `merge`, `recluster` and `fsconvert` move files one at a time (copy, verify, delete
  the source), so while stopped a folder shows up split across both volumes. Every file is whole
  on at least one side. A file whose name ends in `.dm-partial` is a copy in progress: leave it
  to `resume`, do not delete or rename it.
- If `ntfs-shrink` stopped before anything moved, `resume` may undo the preparation (the retype
  and the masked boot sectors) and end there. Run `ntfs-shrink` again.
- If `allocate` stopped in the recovery-partition steps (`reagentc`), `resume` continues there
  too. Afterwards check that `reagentc /info` shows Windows RE as Enabled.

## 2. An operation without a journal stopped

For these the disk itself is the record, or nothing is published until the end: **run the same
command again**.

| Operation | State when stopped | What to do |
|---|---|---|
| `convert` (data disk, MBR <-> GPT) | The disk always reads as one format or the other | Run the same `convert` again |
| `copy`, `restore --new` | The GPT entry is written only after the data verifies, so no half-made partition is visible | Run the same command again. If it stopped after the entry was written, the copy is complete and only a `--size` grow may be left (extend with `Resize-Partition`) |
| `restore --part` | The overwritten partition is half-written. The image is untouched | Run the same `restore` again |
| `backup` | The final file name appears only after the image verifies. The source is never written | A leftover `<file>.tmp` is an unfinished image: delete it and start over |
| `wipe` | A partition wipe writes only its own range; a whole-disk wipe erases the table first | Run it again |
| `resize`, `delete`, `format`, `letter`, `label`, `set-type`, `set-attr` | One write each | Check with `partmove list <disk#>`; run again if needed |
| `create` | GPT entry → format → drive letter, in that order | Check with `partmove list <disk#>` first; if the new partition is there, do not run `create` again. If it has no filesystem, run `partmove format <disk#> <part#> --fs ... --apply`; if it only lacks a letter, `partmove letter <disk#> <part#> --set <X> --apply` |
| `ssdclone` | The source is opened read-only and is intact. The target's GPT is written last, so a half-written target does not look like a valid disk | Run it again. If it refuses because the target has a partition table, empty the target with `diskpart` `clean` first |
| `convert --allow-system-disk` (mbr2gpt) | The tool prints whether the disk is still MBR or now GPT | Still MBR: nothing changed, BIOS boot works as before. Now GPT: switch the firmware to UEFI boot as the printed steps say. If it stopped with no message (a power loss), check the disk's PartitionStyle with `Get-Disk` (read-only) — MBR or GPT — and follow the same rule |

## 3. A boot-time run (PreOS) stopped or failed

If Windows starts, look at the state first. The GUI shows it in a banner on the home screen.

```
partmove preos --status
```

| State | What to do |
|---|---|
| Reserved, not run yet | Restart (not shut down). To drop it: `partmove preos --cancel` |
| Reservation used, but nothing ran | PreOS found a hibernated Windows or similar and went back without writing anything. Remove the cause (a shut down with fast startup, another Windows left hibernated, a BitLocker disk attached after reserving), then `partmove preos --rearm` and restart |
| `interrupted` | If `--status` says "PreOS re-armed itself" or "the boot default points at the PreOS image", just restart (no `--rearm`). Otherwise `partmove preos --rearm`, then restart |
| `failed` | Read the run log in `--status`, remove the cause, then `partmove preos --rearm` and restart ("Resume" in the GUI banner). `--cancel` is refused while a move is in flight. If nothing is in flight but `--rearm` refuses with "the run failed and the queue no longer matches the disk", run `partmove preos --cancel` and then run the original command again |
| `missing` | The queue file is missing or unreadable. Check access to its volume first. |

If the queue volume cannot be mounted or `journal.txt` cannot be read, cancellation and resumption stop. Leave the files intact, restore access, then run `partmove preos --status` again.
| Succeeded | Nothing to do |

- After a plain power loss PreOS has already re-armed its own next boot: power on and it
  continues. That holds up to the third boot; if that one is cut off too, `--rearm` from Windows.
- If an `allocate --preos` reservation failed after the shrink, the donor is already smaller and
  the space is left unallocated (no reservation or queue remains). Follow the printed guidance.

## 4. Stopped while moving C:, and Windows does not start

Windows cannot start from a half-moved C:.

1. **Power on again.** While C: moves, the default boot entry points at PreOS. After a power
   loss it comes back to PreOS, continues, and returns to Windows.
2. **If that does not bring it back** (a step failed, the default could not be switched, or the
   PreOS image sits on the C: being moved and you see `0xc000000f`): boot the WinPE media made
   with `partmove media`. In the command prompt it opens:

   ```
   partmove preos-run
   ```

   `preos-run` finds the queue itself, continues it, and restarts the PC when it ends
   (success or failure). `partmove preos --status` does not work inside the media (it shows
   "no PreOS queue"). After the restart, check the result from Windows with
   `partmove preos --status`.

- Make the media **before** moving C:. If you did not, the only route is to build it on another
  Windows PC (UEFI, x64) with the same disk-manage version; that route has not been verified.
- The media boots from the firmware's boot menu with Secure Boot left on.
- BitLocker cannot be unlocked inside the media (a move of a still-encrypted partition can be
  continued).

## 5. After ssdclone

- **The clone shows as Offline:** it has the same disk GUID as the source, so this is normal
  while both are attached. Swap the disks and it boots. To use it as a second disk, run
  `Set-Disk -Number <N> -IsOffline $false` in an administrator PowerShell.
- **The clone does not boot:** the source is intact, so put it back and the PC starts as before.
  Then [report it](#reporting).
- **Cloned with `--decrypt`:** the clone is not encrypted. Turn BitLocker back on right after
  the first boot.

## Reporting

Open an [issue](https://github.com/tsuyoshi-otake/disk-manage/issues) (Japanese or English).
These make the cause much easier to find:

- The zip from `partmove diag` (GUI: "Create diagnostics file" on the log screen). It only
  reads. Serial numbers, user names and the computer name are masked.
- The run logs: `%ProgramData%\disk-manage\logs\partmove.log` / `ssdclone.log`
- The command you ran (or the GUI screen), what it printed when it stopped, the kind of disk and
  the partition layout.

Keep the journal and the stopped disk as they are while you wait for an answer.
