---------------------------- MODULE PartMove ----------------------------
(* Model of partmove's crash-safe partition slide (src/engine.rs `run`/`copy`).
   The disk is an array of blocks; logical block k of the partition holds value k+1
   (0 = garbage). Blocks 0 and PLen-1 are the NTFS primary and backup boot sectors;
   while the partition moves they are masked (OEM ID "PARTMOVE", modelled as the
   distinct values M(k)). Persistent state (survives a crash): disk, GPT entry,
   journal. Volatile state: pc, in-memory progress, chunk buffer. A crash may happen
   between any two steps, including between single-block writes of one chunk
   (sectors are atomic, chunks are not, and sectors of one chunk may land in any
   order). After a crash the tool is re-run (`resume`).

   Windows mounts a partition whenever the sector the GPT entry starts at is an NTFS
   boot sector, whatever the partition type says: the MOVING type only keeps a drive
   letter away, it does not stop the mount (seen in the VMware power-loss test, where
   Windows then "repaired" the half-moved source and rewrote its backup boot sector
   over copied data). So mountability is decided by the boot sector, not ptType.  *)
EXTENDS Naturals, Integers, Sequences

CONSTANTS PLen,       \* partition length in blocks
          Old, New,   \* start block before / after the move
          Chunk,      \* max chunk size (the tool uses min(16 MiB, distance/2))
          MaxCrashes, \* bound on crashes so the model is finite and terminates
          Hide,       \* TRUE: retype the partition to MOVING before copying
          Mask,       \* TRUE: Hide also masks both boot sectors (mask_ntfs_boot)
          BackupFirst \* TRUE (the bug): Finish unmasks the backup before the GPT moves even
                      \* where that is the sector the GPT entry still starts at

Right   == New > Old
Size    == (IF Old > New THEN Old ELSE New) + PLen
V(k)    == k + 1
Boot    == {0, PLen - 1}
M(k)    == PLen + 1 + k
Min(a, b) == IF a < b THEN a ELSE b
\* block x holds logical block k, masked or not
Same(x, k) == x = V(k) \/ (k \in Boot /\ x = M(k))
\* an unmasked NTFS boot sector: primary and backup are both complete boot sectors
NtfsBoot(x) == x \in {V(0), V(PLen - 1)}
\* logical blocks already copied when `d` blocks are done (from the end when moving right)
Copied(d)    == IF Right THEN (PLen - d)..(PLen - 1) ELSE 0..(d - 1)
NotCopied(d) == (0..(PLen - 1)) \ Copied(d)

VARIABLES disk, ptStart, ptType,      \* on disk
          jPhase, jDone,              \* journal file
          pc, done, buf, bOff, written, \* process memory
          crashes

vars == <<disk, ptStart, ptType, jPhase, jDone, pc, done, buf, bOff, written, crashes>>

TypeOK ==
    /\ disk \in [0..(Size - 1) -> 0..(2 * PLen)]
    /\ ptStart \in {Old, New}
    /\ ptType \in {"orig", "moving"}
    /\ jPhase \in {"none", "hide", "copy", "finish", "removed"}
    /\ jDone \in 0..PLen /\ done \in 0..PLen
    /\ pc \in {"start", "hide", "mask", "hidden", "read", "write", "journal",
               "finish", "early", "settable", "backup", "cleanup", "done"}

Init ==
    /\ disk = [i \in 0..(Size - 1) |-> IF i >= Old /\ i < Old + PLen THEN V(i - Old) ELSE 0]
    /\ ptStart = Old /\ ptType = "orig"
    /\ jPhase = "none" /\ jDone = 0
    /\ pc = "start" /\ done = 0 /\ buf = <<>> /\ bOff = 0 /\ written = {}
    /\ crashes = 0

\* `move`: no journal yet -> write journal (phase hide)
Begin == /\ pc = "start" /\ jPhase = "none"
         /\ jPhase' = "hide" /\ pc' = "hide"
         /\ UNCHANGED <<disk, ptStart, ptType, jDone, done, buf, bOff, written, crashes>>

\* `resume`: continue from the journal
Resume == /\ pc = "start" /\ jPhase \in {"hide", "copy", "finish"}
          /\ done' = jDone
          /\ pc' = CASE jPhase = "hide" -> "hide" [] jPhase = "copy" -> "read" [] OTHER -> "finish"
          /\ UNCHANGED <<disk, ptStart, ptType, jPhase, jDone, buf, bOff, written, crashes>>

Retype == /\ pc = "hide"
          /\ ptType' = IF Hide THEN "moving" ELSE ptType
          /\ pc' = IF Hide /\ Mask THEN "mask" ELSE "hidden"
          /\ written' = {}
          /\ UNCHANGED <<disk, ptStart, jPhase, jDone, done, buf, bOff, crashes>>

\* mask_ntfs_boot: one boot sector at a time, in either order (flushed only after both);
\* idempotent, so a Hide re-run finds them masked already
MaskBlock == /\ pc = "mask"
             /\ \E k \in Boot \ written :
                   /\ disk' = [disk EXCEPT ![Old + k] = IF @ = V(k) THEN M(k) ELSE @]
                   /\ written' = written \cup {k}
             /\ UNCHANGED <<ptStart, ptType, jPhase, jDone, pc, done, buf, bOff, crashes>>

MaskDone == /\ pc = "mask" /\ written = Boot /\ pc' = "hidden"
            /\ UNCHANGED <<disk, ptStart, ptType, jPhase, jDone, done, buf, bOff, written, crashes>>

HideDone == /\ pc = "hidden" /\ jPhase' = "copy" /\ pc' = "read"
            /\ UNCHANGED <<disk, ptStart, ptType, jDone, done, buf, bOff, written, crashes>>

ReadChunk == /\ pc = "read" /\ done < PLen
             /\ LET n == Min(Chunk, PLen - done)
                    off == IF Right THEN PLen - done - n ELSE done
                IN /\ buf' = [i \in 1..n |-> disk[Old + off + i - 1]]
                   /\ bOff' = off
             /\ written' = {} /\ pc' = "write"
             /\ UNCHANGED <<disk, ptStart, ptType, jPhase, jDone, done, crashes>>

\* one sector at a time, in ANY order: a multi-sector WriteFile may land partially, in any order
WriteBlock == /\ pc = "write"
              /\ \E i \in (1..Len(buf)) \ written :
                    /\ disk' = [disk EXCEPT ![New + bOff + i - 1] = buf[i]]
                    /\ written' = written \cup {i}
              /\ UNCHANGED <<ptStart, ptType, jPhase, jDone, pc, done, buf, bOff, crashes>>

WriteDone == /\ pc = "write" /\ written = 1..Len(buf) /\ pc' = "journal"
             /\ UNCHANGED <<disk, ptStart, ptType, jPhase, jDone, done, buf, bOff, written, crashes>>

Journal == /\ pc = "journal"
           /\ done' = done + Len(buf) /\ jDone' = done + Len(buf)
           /\ pc' = "read"
           /\ UNCHANGED <<disk, ptStart, ptType, jPhase, buf, bOff, written, crashes>>

CopyDone == /\ pc = "read" /\ done = PLen
            /\ jPhase' = "finish" /\ pc' = "finish"
            /\ UNCHANGED <<disk, ptStart, ptType, jDone, done, buf, bOff, written, crashes>>

\* finish_boot_sector (idempotent): unmask a copied boot sector at the destination.
\* Both go before the GPT moves: once it points at New, Windows may mount the volume
\* there at any moment and then refuses raw writes into it (#103; not modelled — a
\* refused write is a stop + resume, which Crash covers). The exception is a backup
\* whose slot New+PLen-1 is the very sector the GPT still points at (a left move by
\* PLen-1): an NTFS boot sector there would let Windows mount the moved-away source,
\* so that one waits until after the GPT moves.
UnmaskBlock(k) == disk' = [disk EXCEPT ![New + k] = IF @ = M(k) THEN V(k) ELSE @]
BackupEarly == BackupFirst \/ New + PLen - 1 # Old

UnmaskPrimary == /\ pc = "finish" /\ UnmaskBlock(0)
                 /\ pc' = IF BackupEarly THEN "early" ELSE "settable"
                 /\ UNCHANGED <<ptStart, ptType, jPhase, jDone, done, buf, bOff, written, crashes>>

EarlyBackup == /\ pc = "early" /\ UnmaskBlock(PLen - 1) /\ pc' = "settable"
               /\ UNCHANGED <<ptStart, ptType, jPhase, jDone, done, buf, bOff, written, crashes>>

\* single IOCTL_DISK_SET_DRIVE_LAYOUT_EX: start and type change together
SetTable == /\ pc = "settable"
            /\ ptStart' = New /\ ptType' = "orig"
            /\ pc' = IF BackupEarly THEN "cleanup" ELSE "backup"
            /\ UNCHANGED <<disk, jPhase, jDone, done, buf, bOff, written, crashes>>

UnmaskBackup == /\ pc = "backup" /\ UnmaskBlock(PLen - 1) /\ pc' = "cleanup"
                /\ UNCHANGED <<ptStart, ptType, jPhase, jDone, done, buf, bOff, written, crashes>>

RemoveJournal == /\ pc = "cleanup" /\ jPhase' = "removed" /\ pc' = "done"
                 /\ UNCHANGED <<disk, ptStart, ptType, jDone, done, buf, bOff, written, crashes>>

Crash == /\ pc \notin {"start", "done"} /\ crashes < MaxCrashes
         /\ pc' = "start" /\ done' = 0 /\ buf' = <<>> /\ bOff' = 0 /\ written' = {}
         /\ crashes' = crashes + 1
         /\ UNCHANGED <<disk, ptStart, ptType, jPhase, jDone>>

Step == Begin \/ Resume \/ Retype \/ MaskBlock \/ MaskDone \/ HideDone \/ ReadChunk
        \/ WriteBlock \/ WriteDone \/ Journal \/ CopyDone \/ UnmaskPrimary \/ EarlyBackup
        \/ SetTable \/ UnmaskBackup \/ RemoveJournal

Next == Step \/ Crash \/ (pc = "done" /\ UNCHANGED vars)

Spec == Init /\ [][Next]_vars /\ WF_vars(Step)

-----------------------------------------------------------------------------
(* Safety *)

\* Blocks the journal says are copied really are at the destination.
JournalSound == jPhase \in {"copy", "finish"} => \A k \in Copied(jDone) : Same(disk[New + k], k)

\* Blocks the journal says are NOT copied yet are still intact at the source,
\* so a resume can always re-read them.
SourceIntact == jPhase \in {"hide", "copy"} => \A k \in NotCopied(jDone) : Same(disk[Old + k], k)

\* Whenever Windows could mount the partition (an NTFS boot sector where the GPT entry
\* starts), that range holds the complete, untouched filesystem. (A crash + reboot must
\* never expose a half-moved volume to the OS, which would "repair" it.)
MountableIsWhole == NtfsBoot(disk[ptStart]) => \A k \in 0..(PLen - 1) : Same(disk[ptStart + k], k)

Done == pc = "done" => /\ ptStart = New /\ ptType = "orig"
                       /\ \A k \in 0..(PLen - 1) : disk[New + k] = V(k)

(* Liveness: with finitely many crashes the move always completes. *)
Terminates == <>(pc = "done")
=============================================================================
