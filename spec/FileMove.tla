----------------------------- MODULE FileMove -----------------------------
(* Model of the split/merge file move (src/fmove.rs move_tree / move_one): each
   file of the walk goes source -> `<dst>.dm-partial` (copy, which a crash can
   tear and a bad device can corrupt) -> hash compare -> rename to the final
   name -> delete the source. Power can fail anywhere (bounded by MaxCrashes);
   the rerun (`partmove resume`) walks the source again, so it sees only the
   files whose source still exists. A name that already exists at the
   destination was published by an earlier run: it is hashed against the
   source once more, and the source goes only when they match.

   NoLoss: every file is whole on at least one side, at every instant.
   NeverRefused: a rerun never meets a destination it cannot account for.
   Clean / Completes: the move ends with every file at the destination only.
   The Bug* configs drop the verify, the partial name, or the order. *)
EXTENDS Naturals, FiniteSets

CONSTANTS Files,
          MaxCrashes,
          MaxBad,      \* copies the device silently corrupts
          Verify,      \* TRUE: the copy is hashed before it is published
          Partial,     \* TRUE: copy to `.dm-partial`, publish by rename
          DeleteLast,  \* TRUE: the source is deleted after the rename
          PreexistingPartial \* an unrelated `<dst>.dm-partial` exists

VARIABLES src,   \* file -> "whole" | "none"
          part,  \* file -> "none" | "torn" | "whole" | "bad"   (`.dm-partial`)
          dst,   \* file -> "none" | "torn" | "whole" | "bad"
          pc,    \* "pick" | "check" | "copy" | "copied" | "verify" | "publish" | "delsrc" | "refused" | "end"
          f,     \* the file in hand
          crashes, bads

vars == <<src, part, dst, pc, f, crashes, bads>>
States == {"none", "torn", "whole", "bad", "foreign"}

TypeOK == /\ src \in [Files -> {"whole", "none"}]
          /\ part \in [Files -> States] /\ dst \in [Files -> States]
          /\ pc \in {"pick", "check", "copy", "copied", "verify", "publish", "delsrc", "refused", "end"}
          /\ f \in Files /\ crashes \in 0..MaxCrashes /\ bads \in 0..MaxBad

Init == /\ src = [g \in Files |-> "whole"]
        /\ part = [g \in Files |-> IF PreexistingPartial /\ g = CHOOSE h \in Files : TRUE THEN "foreign" ELSE "none"]
        /\ dst = [g \in Files |-> "none"]
        /\ pc = "pick" /\ f \in Files /\ crashes = 0 /\ bads = 0

\* where the copy is written
Target == IF Partial THEN part ELSE dst

\* walk(): the next file whose source still exists (any order)
\* Staged moves refuse a non-empty destination before starting the
\* per-file protocol. Negative config bypasses that ownership check.
ClaimGuard == TRUE
BypassClaim == FALSE
RejectForeign == /\ pc = "pick" /\ PreexistingPartial /\ ClaimGuard
                 /\ pc' = "refused" /\ UNCHANGED <<src, part, dst, f, crashes, bads>>
Pick == /\ pc = "pick" /\ ~(PreexistingPartial /\ ClaimGuard)
        /\ \E g \in Files : src[g] = "whole" /\ f' = g /\ pc' = "check"
        /\ UNCHANGED <<src, part, dst, crashes, bads>>
Finish == /\ pc = "pick" /\ \A g \in Files : src[g] = "none"
          /\ pc' = "end" /\ UNCHANGED <<src, part, dst, f, crashes, bads>>

\* move_one: the final name exists -> compare hashes, delete the source on a match
Check == /\ pc = "check"
         /\ IF dst[f] /= "none"
              THEN /\ IF dst[f] = "whole"
                        THEN src' = [src EXCEPT ![f] = "none"] /\ pc' = "pick"
                        ELSE src' = src /\ pc' = "refused"
                   /\ UNCHANGED <<part, dst>>
              \* fs.remove(&tmp): a torn or bad partial from an earlier run goes
              ELSE /\ part' = [part EXCEPT ![f] = "none"] /\ pc' = "copy"
                   /\ UNCHANGED <<src, dst>>
         /\ UNCHANGED <<f, crashes, bads>>

\* fs.copy: torn while it runs, then whole (or silently bad)
CopyBegin == /\ pc = "copy"
             /\ IF Partial THEN part' = [part EXCEPT ![f] = "torn"] /\ dst' = dst
                           ELSE dst' = [dst EXCEPT ![f] = "torn"] /\ part' = part
             /\ pc' = "copied" /\ UNCHANGED <<src, f, crashes, bads>>
CopyEnd == /\ pc = "copied"
           /\ \E r \in IF bads < MaxBad THEN {"whole", "bad"} ELSE {"whole"} :
                /\ IF Partial THEN part' = [part EXCEPT ![f] = r] /\ dst' = dst
                              ELSE dst' = [dst EXCEPT ![f] = r] /\ part' = part
                /\ bads' = IF r = "bad" THEN bads + 1 ELSE bads
           /\ pc' = "verify" /\ UNCHANGED <<src, f, crashes>>

\* hash(src) vs hash(tmp): a mismatch removes the copy and fails the run (the
\* source is kept); the user's rerun starts over like after a crash
VerifyStep == /\ pc = "verify"
              /\ IF Verify /\ Target[f] /= "whole"
                   THEN /\ IF Partial THEN part' = [part EXCEPT ![f] = "none"] /\ dst' = dst
                                      ELSE dst' = [dst EXCEPT ![f] = "none"] /\ part' = part
                        /\ pc' = "pick"
                   ELSE /\ pc' = IF DeleteLast THEN "publish" ELSE "delsrc"
                        /\ UNCHANGED <<part, dst>>
              /\ UNCHANGED <<src, f, crashes, bads>>

\* fs.rename(tmp, d): atomic and durable (MoveFileExW write-through)
Publish == /\ pc = "publish"
           /\ IF Partial THEN dst' = [dst EXCEPT ![f] = part[f]] /\ part' = [part EXCEPT ![f] = "none"]
                         ELSE UNCHANGED <<part, dst>>
           /\ pc' = IF DeleteLast THEN "delsrc" ELSE "pick"
           /\ UNCHANGED <<src, f, crashes, bads>>
DelSrc == /\ pc = "delsrc"
          /\ src' = [src EXCEPT ![f] = "none"]
          /\ pc' = IF DeleteLast THEN "pick" ELSE "publish"
          /\ UNCHANGED <<part, dst, f, crashes, bads>>

\* power loss: whatever is on disk stays; the rerun walks again
Crash == /\ pc \notin {"end", "refused"} /\ crashes < MaxCrashes
         /\ crashes' = crashes + 1 /\ pc' = "pick"
         /\ UNCHANGED <<src, part, dst, f, bads>>

Progress == RejectForeign \/ Pick \/ Finish \/ Check \/ CopyBegin \/ CopyEnd \/ VerifyStep \/ Publish \/ DelSrc
\* the run is over (finished, or stopped on a destination it cannot explain)
Stop == pc \in {"end", "refused"} /\ UNCHANGED vars

Next == Progress \/ Crash \/ Stop
Spec == Init /\ [][Next]_vars /\ WF_vars(Progress)

NoLoss == \A g \in Files : src[g] = "whole" \/ dst[g] = "whole"
NeverRefused == pc /= "refused"
Clean == pc = "end" => \A g \in Files : src[g] = "none" /\ part[g] = "none" /\ dst[g] = "whole"
\* A recovery must never delete a partial it did not create. The current
\* `Check` action deliberately demonstrates the old unconditional remove.
ForeignPartialIntact == PreexistingPartial => \E g \in Files : part[g] = "foreign"
Completes == <>(pc = "end")
=============================================================================
