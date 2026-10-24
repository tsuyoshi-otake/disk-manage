---------------------------- MODULE PartMove ----------------------------
(* Model of partmove's crash-safe partition slide (src/main.rs `run`/`copy`).
   The disk is an array of blocks; logical block k of the partition holds value k+1
   (0 = garbage). Persistent state (survives a crash): disk, GPT entry, journal.
   Volatile state: pc, in-memory progress, chunk buffer. A crash may happen between
   any two steps, including between single-block writes of one chunk (sectors are
   atomic, chunks are not, and sectors of one chunk may land in any order).
   After a crash the tool is re-run (`resume`).                                  *)
EXTENDS Naturals, Integers, Sequences

CONSTANTS PLen,       \* partition length in blocks
          Old, New,   \* start block before / after the move
          Chunk,      \* max chunk size (the tool uses min(16 MiB, distance/2))
          MaxCrashes, \* bound on crashes so the model is finite and terminates
          Hide        \* TRUE: retype the partition to MOVING before copying

Right   == New > Old
Size    == (IF Old > New THEN Old ELSE New) + PLen
V(k)    == k + 1
Min(a, b) == IF a < b THEN a ELSE b
\* logical blocks already copied when `d` blocks are done (from the end when moving right)
Copied(d)    == IF Right THEN (PLen - d)..(PLen - 1) ELSE 0..(d - 1)
NotCopied(d) == (0..(PLen - 1)) \ Copied(d)

VARIABLES disk, ptStart, ptType,      \* on disk
          jPhase, jDone,              \* journal file
          pc, done, buf, bOff, written, \* process memory
          crashes

vars == <<disk, ptStart, ptType, jPhase, jDone, pc, done, buf, bOff, written, crashes>>

TypeOK ==
    /\ disk \in [0..(Size - 1) -> 0..PLen]
    /\ ptStart \in {Old, New}
    /\ ptType \in {"orig", "moving"}
    /\ jPhase \in {"none", "hide", "copy", "finish", "removed"}
    /\ jDone \in 0..PLen /\ done \in 0..PLen
    /\ pc \in {"start", "hide", "hidden", "read", "write", "journal", "finish", "cleanup", "done"}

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
          /\ pc' = "hidden"
          /\ UNCHANGED <<disk, ptStart, jPhase, jDone, done, buf, bOff, written, crashes>>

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

\* single IOCTL_DISK_SET_DRIVE_LAYOUT_EX: start and type change together
SetTable == /\ pc = "finish"
            /\ ptStart' = New /\ ptType' = "orig" /\ pc' = "cleanup"
            /\ UNCHANGED <<disk, jPhase, jDone, done, buf, bOff, written, crashes>>

RemoveJournal == /\ pc = "cleanup" /\ jPhase' = "removed" /\ pc' = "done"
                 /\ UNCHANGED <<disk, ptStart, ptType, jDone, done, buf, bOff, written, crashes>>

Crash == /\ pc \notin {"start", "done"} /\ crashes < MaxCrashes
         /\ pc' = "start" /\ done' = 0 /\ buf' = <<>> /\ bOff' = 0 /\ written' = {}
         /\ crashes' = crashes + 1
         /\ UNCHANGED <<disk, ptStart, ptType, jPhase, jDone>>

Step == Begin \/ Resume \/ Retype \/ HideDone \/ ReadChunk \/ WriteBlock \/ WriteDone
        \/ Journal \/ CopyDone \/ SetTable \/ RemoveJournal

Next == Step \/ Crash \/ (pc = "done" /\ UNCHANGED vars)

Spec == Init /\ [][Next]_vars /\ WF_vars(Step)

-----------------------------------------------------------------------------
(* Safety *)

\* Blocks the journal says are copied really are at the destination.
JournalSound == jPhase \in {"copy", "finish"} => \A k \in Copied(jDone) : disk[New + k] = V(k)

\* Blocks the journal says are NOT copied yet are still intact at the source,
\* so a resume can always re-read them.
SourceIntact == jPhase \in {"hide", "copy"} => \A k \in NotCopied(jDone) : disk[Old + k] = V(k)

\* Whenever Windows could mount the partition (type "orig"), the range the GPT points at
\* holds the complete, untouched filesystem. (A crash + reboot must never expose a
\* half-moved volume to the OS, which would "repair" it.)
MountableIsWhole == ptType = "orig" => \A k \in 0..(PLen - 1) : disk[ptStart + k] = V(k)

Done == pc = "done" => /\ ptStart = New /\ ptType = "orig"
                       /\ \A k \in 0..(PLen - 1) : disk[New + k] = V(k)

(* Liveness: with finitely many crashes the move always completes. *)
Terminates == <>(pc = "done")
=============================================================================
