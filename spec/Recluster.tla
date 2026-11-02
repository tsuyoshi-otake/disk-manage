----------------------------- MODULE Recluster -----------------------------
(* Model of the recluster step order (src/recluster.rs run / run_step): the
   target volume P's files move onto a stage volume S, P is reformatted at the
   new cluster size, and the staged files move back to P. The per-file move
   (copy -> .dm-partial -> hash -> rename -> delete the source) is atomic here;
   FileMove.tla proves a crash leaves every file whole on at least one side.

   What this spec adds on top of FileMove:
   - the step ORDER: format erases P only after staging, restore only after
     the format, and the stage is kept until every file is back;
   - the crash/resume wiring: the journal's `done` counter picks the phase a
     rerun re-enters (0 -> stage, 1 -> format, 2 -> restore), and every step
     accepts its own result;
   - the two layers that stop a format over unstaged data: the journal gate
     (StageGuard: `done=1` is written only when the walk moved everything)
     and the pre-format re-tally (CheckStage: the Format step recounts the
     stage and refuses when it does not match what the journal recorded).

   NoLoss: every file is whole on at least one side, at every instant.
   The Bug* configs break one layer each: BugJournalEarly marks staging done
   with files still P-only AND skips the re-tally (format erases them);
   ReclusterDefended keeps the re-tally, which catches the same lying journal;
   BugWipeStage drops the stage while files live only there. *)
EXTENDS Naturals, FiniteSets

CONSTANTS Files,
          MaxCrashes,
          StageGuard,     \* TRUE: `done=1` is journaled only when staging moved everything
          CheckStage,     \* TRUE: the Format step re-tallies the stage and refuses on a gap
          WipeStageEarly  \* TRUE (bug): the stage may be dropped before the run ends

VARIABLES loc,      \* file -> the sides holding a whole copy: subset of {"P","S"}, never empty
          phase,    \* "stage" | "format" | "restore" | "end" | "refused"
          done,     \* journaled steps 0..3 (durable; survives crashes)
          crashes

vars == <<loc, phase, done, crashes>>

TypeOK == /\ loc \in [Files -> SUBSET {"P", "S"}]
          /\ phase \in {"stage", "format", "restore", "end", "refused"}
          /\ done \in 0..3 /\ crashes \in 0..MaxCrashes

Init == /\ loc = [f \in Files |-> {"P"}]
        /\ phase = "stage" /\ done = 0 /\ crashes = 0

Staged  == \A f \in Files : loc[f] = {"S"}
Restored == \A f \in Files : loc[f] = {"P"}

\* step 1: move one file P -> S (the verified move, atomic at this level)
StageMove == /\ phase = "stage"
             /\ \E f \in Files : "S" \notin loc[f] /\ loc' = [loc EXCEPT ![f] = {"S"}]
             /\ UNCHANGED <<phase, done, crashes>>
\* ... and journal done=1 — only when everything moved, unless StageGuard is off
StageDone == /\ phase = "stage"
             /\ StageGuard => Staged
             /\ done' = 1 /\ phase' = "format"
             /\ UNCHANGED <<loc, crashes>>

\* step 2: the re-tally. With CheckStage a stage that is not complete refuses
\* the format outright (the journal said done=1, the recount disagrees).
FormatRefuse == /\ phase = "format" /\ CheckStage /\ ~Staged
                /\ phase' = "refused" /\ UNCHANGED <<loc, done, crashes>>
\* the format itself erases P: every file keeps only its stage-side copy
Format == /\ phase = "format"
          /\ CheckStage => Staged
          /\ loc' = [f \in Files |-> loc[f] \ {"P"}]
          /\ done' = 2 /\ phase' = "restore"
          /\ UNCHANGED crashes

\* step 3: move one file S -> P
RestoreMove == /\ phase = "restore"
               /\ \E f \in Files : "P" \notin loc[f] /\ loc' = [loc EXCEPT ![f] = {"P"}]
               /\ UNCHANGED <<phase, done, crashes>>
RestoreDone == /\ phase = "restore" /\ Restored
               /\ done' = 3 /\ phase' = "end"
               /\ UNCHANGED <<loc, crashes>>

\* the stage folder is removed only when the run is over; the bug config lets
\* it go while files still exist only there
DropStage == /\ (phase = "end" \/ WipeStageEarly)
             /\ \E f \in Files : "S" \in loc[f] /\ loc' = [loc EXCEPT ![f] = @ \ {"S"}]
             /\ UNCHANGED <<phase, done, crashes>>

\* power loss: the journal's `done` picks the phase the rerun re-enters
Crash == /\ phase \notin {"end", "refused"} /\ crashes < MaxCrashes
         /\ crashes' = crashes + 1
         /\ phase' = CASE done = 0 -> "stage"
                       [] done = 1 -> "format"
                       [] OTHER -> "restore"
         /\ UNCHANGED <<loc, done>>

Progress == StageMove \/ StageDone \/ FormatRefuse \/ Format \/ RestoreMove \/ RestoreDone \/ DropStage
Stop == phase \in {"end", "refused"} /\ UNCHANGED vars

Next == Progress \/ Crash \/ Stop
Spec == Init /\ [][Next]_vars /\ WF_vars(Progress)

NoLoss == \A f \in Files : loc[f] /= {}
Completes == <>(phase = "end")
Settles == <>(phase \in {"end", "refused"})
=============================================================================
