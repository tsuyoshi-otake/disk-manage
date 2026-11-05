---------------------------- MODULE NtfsShrink ----------------------------
(* Model of the offline NTFS shrink (#13 stage B, docs/design/13-offline-
   ntfs-shrink.md): every cluster in use past the new end N moves into free
   space below it, the runlists that name it are rewritten, $Bitmap follows,
   and the volume is cut to N. All of it happens while the volume is hidden:
   GPT type MOVING and both boot sectors masked. As in PartMove.tla, Windows
   mounts a partition whose first sector is an NTFS boot sector whatever its
   type says, so the type alone hides nothing.

   The volume is cut down to the pieces whose order matters:
   - two file extents a and b, both mapped by one file record r: a record
     that holds several runs is rewritten once per extent, each time from
     what it holds then;
   - an MFT extent m that holds record r itself. Moving m moves r, so every
     later write of r must land at m's new place;
   - record z ($MFT's base record; records 1-3 are mirrored the same way)
     maps m. m is $MFT's first run, so z lives inside it: moving m moves
     z's home, and the boot sector's MFT LCN (bootM) must follow once z's
     new image stands at both the old and the new place;
   - extent w, $MFTMirr's run: its move is the mirror's. w's own record y
     lives inside m (with a copy inside w), and the boot sector's mirror
     LCN (bootW) follows the same way;
   - $Bitmap's record, whose data size the finish cuts to N's clusters (its
     allocation stays, so this is one record write);
   - the sector of the new backup boot sector, one past the new end. It lies
     in b's source, so writing it early destroys b's data. It is written as
     a copy of the primary boot sector, so it states whatever size the
     primary states at that moment.
   Each extent has a source past N and a destination in free space below N.

   Persistent: the extents' clusters, the records, $Bitmap, the boot sectors,
   the GPT entry, and the journal (on another volume). Volatile: pc, the
   extent in hand, the record image in memory. A crash may come between any
   two steps, including mid-copy (the destination half written) and mid-
   record-write. A torn multi-sector record fails its update sequence check,
   so a reader sees it as unreadable, never as an older or newer record.

   The order this proves (ShrinkSafe), and what breaks without each part:
   1. journal the plan, retype to MOVING, mask both boot sectors
      (BugShrinkTypeOnly: the type alone, Windows mounts the half-done volume);
   2. per extent, in the plan's order: copy it, build its record's new image
      from the record as it stands now (BugShrinkStaleImage: from the plan's
      snapshot, the second write of r undoes the first), journal the image
      (BugShrinkNoWal: a torn record write loses the runlist), write the
      record, and $MFTMirr for z (BugShrinkNoMirror), then move the extent's
      $Bitmap bits, and only then journal it done (BugShrinkDoneEarly: a
      crash in between leaves $Bitmap stale);
   3. cut $Bitmap's record to the new size through the same journaled image,
      state the new size in the primary boot sector, and only then write the
      new backup boot sector as its copy (BugShrinkBackupStale: copied first,
      the backup states the old size) — after every move
      (BugShrinkBackupEarly); re-walk the volume (ShrinkDefended: the re-walk
      refuses to unhide what DoneEarly leaves), unmask the backup, then the
      primary, and set the GPT length and type in one IOCTL. *)
EXTENDS Naturals

CONSTANTS MaxCrashes,
          Mask,        \* TRUE: hiding masks both boot sectors (FALSE: the GPT type only)
          Wal,         \* TRUE: a record's new image is journaled before it is written
          FreshImage,  \* TRUE: that image is built from the record as it is now
          Mirror,      \* TRUE: record z's writes go to $MFTMirr too
          BackupLast,  \* TRUE: the new backup boot sector is written after every move
          TotalFirst,  \* TRUE: the primary states the new size before the backup is copied from it
          DoneLast,    \* TRUE: an extent is journaled done only after $Bitmap follows it
          Verify       \* TRUE: the finish re-walks the volume and will not unhide a bad one

Plain == {"a", "b"}
Ext   == Plain \cup {"m", "w"}
Locs  == {"src", "dst"}
\* A record as a function over Ext: r uses a and b, z uses m, w's record y
\* uses w, "-" elsewhere. Every value has this one shape, so TLC can
\* compare any two.
Vals == Locs \cup {"-", "torn", "junk"}
TORN == [e \in Ext |-> "torn"]
JUNK == [e \in Ext |-> "junk"]
R0 == [a |-> "src", b |-> "src", m |-> "-", w |-> "-"]
Z0 == [a |-> "-", b |-> "-", m |-> "src", w |-> "-"]
W0 == [a |-> "-", b |-> "-", m |-> "-", w |-> "src"]
OkR(x) == x["a"] \in Locs /\ x["b"] \in Locs
OkZ(x) == x["m"] \in Locs
OkW(x) == x["w"] \in Locs
NOWAL == [ext |-> "none", img |-> JUNK]
\* the plan's order: the file extents first, then the mirror, then $MFT's
\* first run — the pointer moves always come last
Orders == {<<"a", "b", "w", "m">>, <<"b", "a", "w", "m">>}

VARIABLES dat,      \* [Plain -> [Locs -> {"D", "P", "X"}]]: data, half copied, junk
          recR,     \* [Locs -> records]: record r where m's source / destination holds it
          recZ,     \* [Locs -> record z]: where m's run holds it, read via bootM
          recZm,    \* [Locs -> z's copy]: where w's run holds it, read via bootW
          recW,     \* [Locs -> w's record y]: inside m
          recWm,    \* [Locs -> y's copy]: inside w
          recB,     \* $Bitmap's record: "C" | "N" (the size its data covers) | "torn"
          bm,       \* [Ext -> [Locs -> BOOLEAN]]: $Bitmap's bits for each place
          bootM,    \* the boot sector's MFT LCN: where z (and m's run) is read
          bootW,    \* its $MFTMirr LCN: where w's run is read
          mask,     \* the primary boot sector is masked
          bkOld,    \* "ntfs" | "masked": the backup boot sector at the old end
          bkNew,    \* "none" | "masked" | "ntfs": the one at the new end (in b's source)
          bkTot,    \* "none" | "C" | "N": the size that new backup states
          total,    \* "C" | "N": the size the primary boot sector states
          ptType, ptLen,                       \* the GPT entry
          jPhase, jOrder, jDone, jWal, jWalB,  \* the journal; jWalB: $Bitmap's record image
          pc, cur, img,                        \* process memory
          crashes

recs == <<recR, recZ, recZm, recW, recWm, recB>>
boot == <<mask, bkOld, bkNew, bkTot, total, bootM, bootW>>
gpt  == <<ptType, ptLen>>
jrnl == <<jPhase, jOrder, jDone, jWal, jWalB>>
vars == <<dat, recs, bm, boot, gpt, jrnl, pc, cur, img, crashes>>

TypeOK ==
    /\ dat \in [Plain -> [Locs -> {"D", "P", "X"}]]
    /\ recR \in [Locs -> [Ext -> Vals]]
    /\ recZ \in [Locs -> [Ext -> Vals]] /\ recZm \in [Locs -> [Ext -> Vals]]
    /\ recW \in [Locs -> [Ext -> Vals]] /\ recWm \in [Locs -> [Ext -> Vals]]
    /\ recB \in {"C", "N", "torn"}
    /\ bm \in [Ext -> [Locs -> BOOLEAN]]
    /\ bootM \in Locs /\ bootW \in Locs
    /\ mask \in BOOLEAN /\ bkOld \in {"ntfs", "masked"} /\ bkNew \in {"none", "masked", "ntfs"}
    /\ bkTot \in {"none", "C", "N"}
    /\ total \in {"C", "N"} /\ ptType \in {"orig", "moving"} /\ ptLen \in {"C", "N"}
    /\ jPhase \in {"none", "hide", "move", "finish", "removed"}
    /\ jOrder \in Orders \cup {<<>>} /\ jDone \in 0..4
    /\ jWal \in [ext : Ext \cup {"none"}, img : [Ext -> Vals]]
    /\ jWalB \in {"none", "N"}
    /\ cur \in Ext \cup {"none"} /\ img \in [Ext -> Vals]
    /\ crashes \in 0..MaxCrashes

Init ==
    /\ dat = [e \in Plain |-> [l \in Locs |-> IF l = "src" THEN "D" ELSE "X"]]
    /\ recR = [l \in Locs |-> IF l = "src" THEN R0 ELSE JUNK]
    /\ recZ = [l \in Locs |-> IF l = "src" THEN Z0 ELSE JUNK]
    /\ recZm = [l \in Locs |-> IF l = "src" THEN Z0 ELSE JUNK]
    /\ recW = [l \in Locs |-> IF l = "src" THEN W0 ELSE JUNK]
    /\ recWm = [l \in Locs |-> IF l = "src" THEN W0 ELSE JUNK]
    /\ recB = "C"
    /\ bm = [e \in Ext |-> [l \in Locs |-> l = "src"]]
    /\ bootM = "src" /\ bootW = "src"
    /\ mask = FALSE /\ bkOld = "ntfs" /\ bkNew = "none" /\ bkTot = "none" /\ total = "C"
    /\ ptType = "orig" /\ ptLen = "C"
    /\ jPhase = "none" /\ jOrder = <<>> /\ jDone = 0 /\ jWal = NOWAL /\ jWalB = "none"
    /\ pc = "start" /\ cur = "none" /\ img = JUNK /\ crashes = 0

\* Where things are, read off the disk the way a mount would: the boot
\* sector's MFT LCN names the run z lives in; z says where m (and with it
\* record r) is, and w's record says where w is — the mirror's own pointer
\* must agree.
ZNow == recZ[bootM]
WNow == recW[bootM]
MLoc == IF OkZ(ZNow) THEN ZNow["m"] ELSE "none"
WLoc == IF OkW(WNow) THEN WNow["w"] ELSE "none"
RNow == IF MLoc \in Locs THEN recR[MLoc] ELSE TORN
Loc(e) == IF e = "m" THEN MLoc ELSE IF e = "w" THEN WLoc
         ELSE IF OkR(RNow) THEN RNow[e] ELSE "none"

\* The volume a mount (or chkdsk) would find, if it states size t: readable,
\* mirrored records, every run on its data, $Bitmap exactly the runs and
\* sized for t, and at size N nothing past the end and a backup boot sector
\* at the new end that states N too.
Whole(t) ==
    /\ OkZ(ZNow) /\ recZm[bootW] = ZNow
    /\ OkW(WNow) /\ recWm[bootW] = WNow /\ WLoc = bootW
    /\ OkR(RNow)
    /\ recB = t
    /\ \A e \in Plain : dat[e][Loc(e)] = "D"
    /\ \A e \in Ext : \A l \in Locs : bm[e][l] = (l = Loc(e))
    /\ (t = "N") => ((\A e \in Ext : Loc(e) = "dst") /\ bkNew # "none" /\ bkTot = "N")

\* The records a rerun will act on: a journaled image replaces the one on disk.
EffZ == IF jWal.ext = "m" THEN jWal.img ELSE ZNow
EffW == IF jWal.ext = "w" THEN jWal.img ELSE WNow
EffMLoc == IF OkZ(EffZ) THEN EffZ["m"] ELSE "none"
EffWLoc == IF OkW(EffW) THEN EffW["w"] ELSE "none"
EffR == IF jWal.ext \in Plain THEN jWal.img
        ELSE IF EffMLoc \in Locs THEN recR[EffMLoc] ELSE TORN
EffLoc(e) == IF e = "m" THEN EffMLoc ELSE IF e = "w" THEN EffWLoc
            ELSE IF OkR(EffR) THEN EffR[e] ELSE "none"
EffB == IF jWalB = "N" THEN "N" ELSE recB

-----------------------------------------------------------------------------
\* `shrink`: no journal yet -> journal the plan (its order of extents)
Begin == /\ pc = "start" /\ jPhase = "none"
         /\ \E o \in Orders : jOrder' = o
         /\ jPhase' = "hide" /\ pc' = "hide"
         /\ UNCHANGED <<dat, recs, bm, boot, gpt, jDone, jWal, jWalB, cur, img, crashes>>

\* `resume`: pick up where the journal stands; a journaled image is written first
Resume == /\ pc = "start" /\ jPhase \in {"hide", "move", "finish"}
          /\ pc' = CASE jPhase = "hide" -> "hide"
                     [] jPhase = "move" /\ jWal.ext # "none" -> "write"
                     [] jPhase = "move" -> "next"
                     [] OTHER -> "finish"
          /\ cur' = IF jWal.ext # "none" THEN jWal.ext ELSE "none"
          /\ img' = jWal.img
          /\ UNCHANGED <<dat, recs, bm, boot, gpt, jrnl, crashes>>

Retype == /\ pc = "hide" /\ ptType' = "moving"
          /\ pc' = IF Mask THEN "mask" ELSE "hidden"
          /\ UNCHANGED <<dat, recs, bm, boot, ptLen, jrnl, cur, img, crashes>>

\* mask_ntfs_boot: both boot sectors, in either order; idempotent
MaskPrimary == /\ pc = "mask" /\ ~mask /\ mask' = TRUE
               /\ UNCHANGED <<dat, recs, bm, bkOld, bkNew, bkTot, total, bootM, bootW, gpt, jrnl, pc, cur, img, crashes>>
MaskBackup == /\ pc = "mask" /\ bkOld = "ntfs" /\ bkOld' = "masked"
              /\ UNCHANGED <<dat, recs, bm, mask, bkNew, bkTot, total, bootM, bootW, gpt, jrnl, pc, cur, img, crashes>>
MaskDone == /\ pc = "mask" /\ mask /\ bkOld = "masked" /\ pc' = "hidden"
            /\ UNCHANGED <<dat, recs, bm, boot, gpt, jrnl, cur, img, crashes>>

HideDone == /\ pc = "hidden" /\ jPhase' = "move"
            /\ pc' = IF BackupLast THEN "next" ELSE "early"
            /\ UNCHANGED <<dat, recs, bm, boot, gpt, jOrder, jDone, jWal, jWalB, cur, img, crashes>>

Pick == /\ pc = "next" /\ jDone < 4
        /\ cur' = jOrder[jDone + 1] /\ pc' = "copy0"
        /\ UNCHANGED <<dat, recs, bm, boot, gpt, jrnl, img, crashes>>

MovesDone == /\ pc = "next" /\ jDone = 4
             /\ jPhase' = "finish" /\ pc' = "finish"
             /\ UNCHANGED <<dat, recs, bm, boot, gpt, jOrder, jDone, jWal, jWalB, cur, img, crashes>>

\* copy the extent to its destination: half of it, then the rest (moving m
\* carries every record the run holds — r, z and w's own record y; moving w
\* carries the mirror's copies)
CopyHalf == /\ pc = "copy0"
            /\ IF cur \in Plain
               THEN dat' = [dat EXCEPT ![cur]["dst"] = "P"]
                    /\ UNCHANGED <<recR, recZ, recW, recZm, recWm>>
               ELSE IF cur = "m"
                    THEN /\ recR' = [recR EXCEPT !["dst"] = JUNK]
                         /\ recZ' = [recZ EXCEPT !["dst"] = JUNK]
                         /\ recW' = [recW EXCEPT !["dst"] = JUNK]
                         /\ UNCHANGED <<dat, recZm, recWm>>
                    ELSE /\ recZm' = [recZm EXCEPT !["dst"] = JUNK]
                         /\ recWm' = [recWm EXCEPT !["dst"] = JUNK]
                         /\ UNCHANGED <<dat, recR, recZ, recW>>
            /\ pc' = "copy1"
            /\ UNCHANGED <<recB, bm, boot, gpt, jrnl, cur, img, crashes>>
CopyRest == /\ pc = "copy1"
            /\ IF cur \in Plain
               THEN dat' = [dat EXCEPT ![cur]["dst"] = dat[cur]["src"]]
                    /\ UNCHANGED <<recR, recZ, recW, recZm, recWm>>
               ELSE IF cur = "m"
                    THEN /\ recR' = [recR EXCEPT !["dst"] = recR["src"]]
                         /\ recZ' = [recZ EXCEPT !["dst"] = recZ["src"]]
                         /\ recW' = [recW EXCEPT !["dst"] = recW["src"]]
                         /\ UNCHANGED <<dat, recZm, recWm>>
                    ELSE /\ recZm' = [recZm EXCEPT !["dst"] = recZm["src"]]
                         /\ recWm' = [recWm EXCEPT !["dst"] = recWm["src"]]
                         /\ UNCHANGED <<dat, recR, recZ, recW>>
            /\ pc' = "image"
            /\ UNCHANGED <<recB, bm, boot, gpt, jrnl, cur, img, crashes>>

\* the extent's record with its run at the destination, built from the record
\* as it stands (FreshImage) or as the plan read it; a torn record has no image
Image == /\ pc = "image"
         /\ LET base == CASE cur = "m" /\ FreshImage -> ZNow
                          [] cur = "m" -> Z0
                          [] cur = "w" /\ FreshImage -> WNow
                          [] cur = "w" -> W0
                          [] FreshImage -> RNow
                          [] OTHER -> R0
            IN /\ IF cur = "m" THEN OkZ(base)
                  ELSE IF cur = "w" THEN OkW(base) ELSE OkR(base)
               /\ img' = [base EXCEPT ![cur] = "dst"]
         /\ pc' = IF Wal THEN "wal" ELSE "write"
         /\ UNCHANGED <<dat, recs, bm, boot, gpt, jrnl, cur, crashes>>

WalWrite == /\ pc = "wal" /\ jWal' = [ext |-> cur, img |-> img] /\ pc' = "write"
            /\ UNCHANGED <<dat, recs, bm, boot, gpt, jPhase, jOrder, jDone, jWalB, cur, img, crashes>>

\* write the record where it lives now — and everywhere it can be read
\* from: z and y land at both their run's spots at once, so whichever spot
\* a resume or a mount lands on, the newest image is there. The write may
\* tear (TORN) the live copy before it lands.
WriteTorn == /\ pc = "write"
             /\ CASE cur = "m" -> /\ recZ' = [recZ EXCEPT ![bootM] = TORN]
                                  /\ UNCHANGED <<recR, recW>>
                   [] cur = "w" -> /\ recW' = [recW EXCEPT ![bootM] = TORN]
                                   /\ UNCHANGED <<recR, recZ>>
                   [] OTHER -> /\ MLoc \in Locs
                              /\ recR' = [recR EXCEPT ![MLoc] = TORN]
                              /\ UNCHANGED <<recZ, recW>>
             /\ pc' = "write1"
             /\ UNCHANGED <<dat, recZm, recWm, recB, bm, boot, gpt, jrnl, cur, img, crashes>>
WriteLand == /\ pc = "write1"
             /\ CASE cur = "m" -> /\ recZ' = [l \in Locs |-> img]
                                  /\ UNCHANGED <<recR, recW>>
                   [] cur = "w" -> /\ recW' = [l \in Locs |-> img]
                                   /\ UNCHANGED <<recR, recZ>>
                   [] OTHER -> /\ MLoc \in Locs
                              /\ recR' = [recR EXCEPT ![MLoc] = img]
                              /\ UNCHANGED <<recZ, recW>>
             /\ pc' = CASE cur \in {"m", "w"} /\ Mirror -> "mirror"
                        [] DoneLast -> "bitmap"
                        [] OTHER -> "jdone"
             /\ UNCHANGED <<dat, recZm, recWm, recB, bm, boot, gpt, jrnl, cur, img, crashes>>

\* the mirrored copy too: z's lives inside w, y's inside w as well — both
\* land at every spot w's run can be read from
MirrorTorn == /\ pc = "mirror"
              /\ IF cur = "m" THEN recZm' = [recZm EXCEPT ![bootW] = TORN] /\ recWm' = recWm
                 ELSE recWm' = [recWm EXCEPT ![bootW] = TORN] /\ recZm' = recZm
              /\ pc' = "mirror1"
              /\ UNCHANGED <<dat, recR, recZ, recW, recB, bm, boot, gpt, jrnl, cur, img, crashes>>
MirrorLand == /\ pc = "mirror1"
              /\ IF cur = "m" THEN recZm' = [l \in Locs |-> img] /\ recWm' = recWm
                 ELSE recWm' = [l \in Locs |-> img] /\ recZm' = recZm
              /\ pc' = IF DoneLast THEN "bitmap" ELSE "jdone"
              /\ UNCHANGED <<dat, recR, recZ, recW, recB, bm, boot, gpt, jrnl, cur, img, crashes>>

\* $Bitmap for a plain extent: set the destination's bits, clear the
\* source's, in either order
BmSet == /\ pc = "bitmap" /\ cur \in Plain /\ ~bm[cur]["dst"]
         /\ bm' = [bm EXCEPT ![cur]["dst"] = TRUE]
         /\ UNCHANGED <<dat, recs, boot, gpt, jrnl, pc, cur, img, crashes>>
BmClear == /\ pc = "bitmap" /\ cur \in Plain /\ bm[cur]["src"]
           /\ bm' = [bm EXCEPT ![cur]["src"] = FALSE]
           /\ UNCHANGED <<dat, recs, boot, gpt, jrnl, pc, cur, img, crashes>>
BmDone == /\ pc = "bitmap" /\ cur \in Plain /\ bm[cur]["dst"] /\ ~bm[cur]["src"]
          /\ pc' = IF DoneLast THEN "jdone" ELSE "next"
          /\ UNCHANGED <<dat, recs, bm, boot, gpt, jrnl, cur, img, crashes>>

\* a pointer move ends its bitmap work around the flip: destination marked,
\* the boot sector's pointer follows, the source freed — every write is
\* idempotent, so a rerun lands the same state wherever the crash hit
PmSet == /\ pc = "bitmap" /\ cur \in {"m", "w"}
         /\ bm' = [bm EXCEPT ![cur]["dst"] = TRUE]
         /\ pc' = "flip"
         /\ UNCHANGED <<dat, recs, boot, gpt, jrnl, cur, img, crashes>>
Flip == /\ pc = "flip"
        /\ IF cur = "m" THEN bootM' = "dst" /\ bootW' = bootW
           ELSE bootW' = "dst" /\ bootM' = bootM
        /\ pc' = "pmclear"
        /\ UNCHANGED <<dat, recs, bm, mask, bkOld, bkNew, bkTot, total, gpt, jrnl, cur, img, crashes>>
PmClear == /\ pc = "pmclear"
           /\ bm' = [bm EXCEPT ![cur]["src"] = FALSE]
           /\ pc' = IF DoneLast THEN "jdone" ELSE "next"
           /\ UNCHANGED <<dat, recs, boot, gpt, jrnl, cur, img, crashes>>

JDone == /\ pc = "jdone" /\ jDone' = jDone + 1 /\ jWal' = NOWAL
         /\ pc' = IF DoneLast THEN "next" ELSE "bitmap"
         /\ UNCHANGED <<dat, recs, bm, boot, gpt, jPhase, jOrder, jWalB, cur, img, crashes>>

\* a rerun that finds the volume unhidden already has only the GPT left: it
\* may be mounted by now, and nothing is to be written into it
FinishEnter == /\ pc = "finish"
               /\ pc' = IF Mask /\ ~mask THEN "settable" ELSE "trunc"
               /\ UNCHANGED <<dat, recs, bm, boot, gpt, jrnl, cur, img, crashes>>

\* $Bitmap's record with its data cut to N's clusters: journaled first, and a
\* rerun after a torn write writes the journaled image again
TruncImage == /\ pc = "trunc"
              /\ IF Wal THEN (jWalB = "N" \/ recB # "torn") /\ jWalB' = "N"
                 ELSE recB # "torn" /\ jWalB' = jWalB
              /\ pc' = "trunc1"
              /\ UNCHANGED <<dat, recs, bm, boot, gpt, jPhase, jOrder, jDone, jWal, cur, img, crashes>>
TruncTorn == /\ pc = "trunc1" /\ recB' = "torn" /\ pc' = "trunc2"
             /\ UNCHANGED <<dat, recR, recZ, recZm, recW, recWm, bm, boot, gpt, jrnl, cur, img, crashes>>
TruncLand == /\ pc = "trunc2" /\ recB' = "N"
             /\ pc' = IF TotalFirst THEN "total" ELSE "newbackup"
             /\ UNCHANGED <<dat, recR, recZ, recZm, recW, recWm, bm, boot, gpt, jrnl, cur, img, crashes>>

\* the primary boot sector states the new size (still masked)
SetTotal == /\ pc = "total" /\ total' = "N"
            /\ pc' = IF TotalFirst THEN "newbackup" ELSE "verify"
            /\ UNCHANGED <<dat, recs, bm, mask, bkOld, bkNew, bkTot, bootM, bootW, gpt, jrnl, cur, img, crashes>>

\* the new backup boot sector, one past the new end (a sector of b's source),
\* written as a copy of the primary: masked, and stating the primary's size
NewBackup == /\ pc \in {"newbackup", "early"}
             /\ bkNew' = IF Mask THEN "masked" ELSE "ntfs"
             /\ bkTot' = total
             /\ dat' = [dat EXCEPT !["b"]["src"] = "X"]
             /\ pc' = CASE pc = "early" -> "next" [] TotalFirst -> "verify" [] OTHER -> "total"
             /\ UNCHANGED <<recs, bm, mask, bkOld, total, bootM, bootW, gpt, jrnl, cur, img, crashes>>

\* the self-check: re-walk the whole volume at the new size; a bad one stays
\* hidden with its journal, for a human to look at
VerifyStep == /\ pc = "verify"
              /\ pc' = IF Verify /\ ~Whole("N") THEN "failed" ELSE "unmask"
              /\ UNCHANGED <<dat, recs, bm, boot, gpt, jrnl, cur, img, crashes>>

UnmaskBackup == /\ pc = "unmask" /\ bkNew' = "ntfs" /\ pc' = "unmask1"
                /\ UNCHANGED <<dat, recs, bm, mask, bkOld, bkTot, total, bootM, bootW, gpt, jrnl, cur, img, crashes>>
UnmaskPrimary == /\ pc = "unmask1" /\ mask' = FALSE /\ pc' = "settable"
                 /\ UNCHANGED <<dat, recs, bm, bkOld, bkNew, bkTot, total, bootM, bootW, gpt, jrnl, cur, img, crashes>>

\* one IOCTL_DISK_SET_DRIVE_LAYOUT_EX: the new length and the type together
SetTable == /\ pc = "settable" /\ ptLen' = "N" /\ ptType' = "orig" /\ pc' = "cleanup"
            /\ UNCHANGED <<dat, recs, bm, boot, jrnl, cur, img, crashes>>

RemoveJournal == /\ pc = "cleanup" /\ jPhase' = "removed" /\ pc' = "done"
                 /\ UNCHANGED <<dat, recs, bm, boot, gpt, jOrder, jDone, jWal, jWalB, cur, img, crashes>>

Crash == /\ pc \notin {"start", "done", "failed"} /\ crashes < MaxCrashes
         /\ pc' = "start" /\ cur' = "none" /\ img' = JUNK /\ crashes' = crashes + 1
         /\ UNCHANGED <<dat, recs, bm, boot, gpt, jrnl>>

Step == Begin \/ Resume \/ Retype \/ MaskPrimary \/ MaskBackup \/ MaskDone \/ HideDone
        \/ Pick \/ MovesDone \/ CopyHalf \/ CopyRest \/ Image \/ WalWrite \/ WriteTorn
        \/ WriteLand \/ MirrorTorn \/ MirrorLand \/ BmSet \/ BmClear \/ BmDone
        \/ PmSet \/ Flip \/ PmClear \/ JDone
        \/ FinishEnter \/ TruncImage \/ TruncTorn \/ TruncLand \/ SetTotal \/ NewBackup
        \/ VerifyStep \/ UnmaskBackup \/ UnmaskPrimary \/ SetTable \/ RemoveJournal

Next == Step \/ Crash \/ (pc \in {"done", "failed"} /\ UNCHANGED vars)

Spec == Init /\ [][Next]_vars /\ WF_vars(Step)

-----------------------------------------------------------------------------
(* Safety *)

\* Every record a rerun acts on is readable, and every file's data is where
\* those records say it is.
NoLoss == /\ OkZ(EffZ) /\ OkW(EffW) /\ OkR(EffR) /\ EffB # "torn"
          /\ \A e \in Plain : dat[e][EffR[e]] = "D"

\* An extent the journal calls done is wholly at its destination: data,
\* runlist and $Bitmap.
JournalSound == jPhase \in {"move", "finish"} =>
    \A i \in 1..jDone : LET e == jOrder[i] IN
        /\ EffLoc(e) = "dst"
        /\ e \in Plain => dat[e]["dst"] = "D"
        /\ bm[e]["dst"] /\ ~bm[e]["src"]

\* Whenever Windows could mount the partition (an unmasked NTFS boot sector
\* whose volume fits the partition), the volume is whole, and at the new size
\* its backup boot sector is unmasked too.
Mountable == ~mask /\ (total = "C" => ptLen = "C")
MountableIsWhole == Mountable => (Whole(total) /\ (total = "N" => bkNew = "ntfs"))

DoneOK == pc = "done" => /\ ptType = "orig" /\ ptLen = "N" /\ ~mask /\ total = "N"
                         /\ bkNew = "ntfs" /\ Whole("N")

(* Liveness: with finitely many crashes the shrink always completes. *)
Terminates == <>(pc = "done")

\* ... or, with the re-walk refusing a bad volume, at least stops for good.
Settles == <>(pc \in {"done", "failed"})
=============================================================================
