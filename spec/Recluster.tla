----------------------------- MODULE Recluster -----------------------------
(* Shared staged NTFS/FAT32 protocol. FileMove proves each file transfer.
   done, formatting, the owner marker and the expected tree survive crashes.
   loc models verified file contents. An unavailable stage still contains
   those bytes, whereas deleting it early actually destroys them.
   Fault-free runs with finite crashes must complete. Environmental faults
   may require operator intervention and must settle without data loss. *)
EXTENDS Naturals

CONSTANTS Files, MaxCrashes, StageGuard, CheckStage, StageOwnerGuard,
          SourceWalkOK, MissingStageGuard, WipeStageEarly, Faults, IgnoreWalkError
VARIABLES loc, phase, done, stage, crashes, extra, formatting, raw
vars == <<loc, phase, done, stage, crashes, extra, formatting, raw>>
TypeOK == /\ loc \in [Files -> SUBSET {"P","S"}]
          /\ phase \in {"stage","format","restore","cleanup","end","refused"}
          /\ stage \in {"absent","ours","foreign","missing","unreadable"}
          /\ done \in 0..3 /\ crashes \in 0..MaxCrashes
          /\ extra \in {"none","present","lost"} /\ formatting \in BOOLEAN /\ raw \in BOOLEAN
Init == /\ loc = [f \in Files |-> {"P"}]
        /\ phase = "stage" /\ done = 0 /\ stage = "absent" /\ crashes = 0
        /\ extra = "none" /\ formatting = FALSE /\ raw = FALSE
Staged == \A f \in Files : loc[f] = {"S"}
Restored == \A f \in Files : loc[f] = {"P"}
Owned == stage = "ours" \/ (~StageOwnerGuard /\ stage = "foreign")
Claim == /\ phase = "stage" /\ stage = "absent"
         /\ stage' \in IF Faults THEN {"ours","foreign"} ELSE {"ours"}
         /\ UNCHANGED <<loc, phase, done, crashes, extra, formatting, raw>>
StageMove == /\ phase = "stage" /\ Owned
             /\ \E f \in Files : "P" \in loc[f] /\ loc' = [loc EXCEPT ![f] = {"S"}]
             /\ UNCHANGED <<phase, done, stage, crashes, extra, formatting, raw>>
StageDone == /\ phase = "stage" /\ Owned /\ (StageGuard => Staged)
             /\ done' = 1 /\ phase' = "format"
             /\ UNCHANGED <<loc, stage, crashes, extra, formatting, raw>>

\* A user can add a file after staging. It is outside the original manifest.
AddFile == /\ Faults /\ phase = "format" /\ extra = "none" /\ ~raw
           /\ extra' = "present"
           /\ UNCHANGED <<loc, phase, done, stage, crashes, formatting, raw>>
LoseAccess == /\ Faults /\ stage = "ours" /\ phase \in {"format","restore"}
              /\ stage' \in {"missing","unreadable"}
              /\ UNCHANGED <<loc, phase, done, crashes, extra, formatting, raw>>
SafeToFormat == /\ Owned /\ (CheckStage => Staged)
                /\ IF raw THEN formatting
                   ELSE IF SourceWalkOK THEN extra = "none" ELSE IgnoreWalkError
BeginFormat == /\ phase = "format" /\ SafeToFormat /\ ~formatting
               /\ formatting' = TRUE
               /\ UNCHANGED <<loc, phase, done, stage, crashes, extra, raw>>
\* A power cut after the destructive call can leave an unlistable RAW volume.
Erase == /\ phase = "format" /\ formatting /\ SafeToFormat /\ ~raw
         /\ loc' = [f \in Files |-> loc[f] \ {"P"}]
         /\ extra' = IF extra = "present" THEN "lost" ELSE extra
         /\ raw' = TRUE
         /\ UNCHANGED <<phase, done, stage, crashes, formatting>>
FormatDone == /\ phase = "format" /\ formatting /\ raw /\ SafeToFormat
              /\ raw' = FALSE /\ done' = 2 /\ phase' = "restore"
              /\ UNCHANGED <<loc, stage, crashes, extra, formatting>>
Refuse == /\ \/ phase = "stage" /\ stage = "foreign" /\ StageOwnerGuard
             \/ phase = "format" /\ ~SafeToFormat
             \/ phase = "restore" /\ ~Owned
          /\ phase' = "refused"
          /\ UNCHANGED <<loc, done, stage, crashes, extra, formatting, raw>>
RestoreMove == /\ phase = "restore" /\ Owned
               /\ \E f \in Files : "S" \in loc[f] /\ loc' = [loc EXCEPT ![f] = {"P"}]
               /\ UNCHANGED <<phase, done, stage, crashes, extra, formatting, raw>>
RestoreDone == /\ phase = "restore"
               /\ ((Owned /\ Restored) \/ (~MissingStageGuard /\ stage = "missing"))
               /\ done' = 3 /\ phase' = "cleanup"
               /\ UNCHANGED <<loc, stage, crashes, extra, formatting, raw>>
Cleanup == /\ stage = "ours" /\ (phase = "cleanup" \/ WipeStageEarly)
           /\ loc' = [f \in Files |-> loc[f] \ {"S"}]
           /\ stage' = "absent" /\ phase' = "end"
           /\ UNCHANGED <<done, crashes, extra, formatting, raw>>
Crash == /\ phase \notin {"end","refused"} /\ crashes < MaxCrashes
         /\ crashes' = crashes + 1
         /\ phase' = CASE done = 0 -> "stage" [] done = 1 -> "format"
                       [] done = 2 -> "restore" [] OTHER -> "cleanup"
         /\ UNCHANGED <<loc, done, stage, extra, formatting, raw>>
Progress == Claim \/ StageMove \/ StageDone \/ AddFile \/ LoseAccess \/ BeginFormat
            \/ Erase \/ FormatDone \/ Refuse \/ RestoreMove \/ RestoreDone \/ Cleanup
Stop == phase \in {"end","refused"} /\ UNCHANGED vars
Next == Progress \/ Crash \/ Stop
Spec == Init /\ [][Next]_vars /\ WF_vars(Progress)
NoLoss == extra # "lost" /\ \A f \in Files : loc[f] # {}
NoForeignStageUse == stage = "foreign" => \A f \in Files : "S" \notin loc[f]
CompletedRestored == done = 3 => Restored
Completes == <>(phase = "end")
Settles == <>(phase \in {"end","refused"})
=============================================================================
