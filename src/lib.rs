//! partmove core: everything that does not touch Win32, so it can be tested against an
//! in-memory disk (tests/pbt.rs) and mutation-tested.

/// `allocate`: the shrink/move/extend composite and its composite journal
pub mod alloc;
/// the pure rules behind `letter` / `label` / `set-type` / `set-attr` / `align-check`
pub mod attr;
pub mod bitlocker;
/// bounded waits: steps that can hang on a busy system give up with an error (#60)
pub mod deadline;
pub mod clone;
/// `diag`: the problem-report bundle and its redaction (#62)
pub mod diag;
pub mod engine;
pub mod gpt;
pub mod guid;
/// the NTFS allocation bitmap read back from the raw (dismounted) volume
pub mod ntfs;
/// the whole-volume NTFS map and its consistency check under the offline shrink (#13)
pub mod ntfsmap;
/// the offline NTFS shrink planner (#13): which allocated clusters past the
/// new end move into the free space below it, and each rewritten runlist
pub mod shrink;
pub mod shrinkrun;
/// PagingFiles entries: which drives hold a pagefile, and moving it off a drive
pub mod pagefile;
pub mod support;
pub mod layout;
/// `convert`: data-disk MBR <-> GPT conversion — parsing, type maps, refusal
/// rules and the crash-safe write order
pub mod convert;
/// `convert --allow-system-disk`: the running system disk's MBR -> GPT via
/// Windows' own mbr2gpt.exe — pre-flight checks, exit codes, post-verification
/// and next-steps guidance (the conversion itself is never written by us)
pub mod sysconvert;
/// `copy`: one partition onto free space of another GPT disk — placement, size
/// rules, refusals, and the copy-then-publish order (the GPT entry is the commit)
pub mod copy;
/// `create`/`delete`/`format`: free-extent search, the GPT entry to write, and the
/// protection refusals (system partitions, pagefile, BitLocker)
pub mod partops;
/// PreOS execution (#14): the signed queue file, where it may live, the result
/// file, and the move-only composite the WinRE-derived boot runs
pub mod preos;
/// `media` (#14): hand-booted WinPE media — the four-file tree and its write
/// order, the target refusal rules, the store-scoped bcdedit/oscdimg argument
/// lists, and the injected launch files
pub mod media;
/// `resize`: shrink/extend one partition in place — direction, the extend
/// ceiling, and the host-fact checks (NTFS, BitLocker, the Windows shrink floor)
pub mod resize;
/// `wipe`: zero-fill loops with `--verify` readback, and the whole-disk refusals
/// (the partition refusals are partops' protection matrix)
pub mod wipe;
/// `recover`: deleted-partition candidates in unallocated space — boot-sector
/// detection, BPB/MFT validation, and the restore-time checks
pub mod recover;
/// `check` (#83): chkdsk's refusal rules and exit-code meaning, and the
/// read-only surface scan over a partition's byte range
pub mod check;
/// `partmove fsconvert` — FAT/FAT32 -> NTFS planning and refusal rules (#82).
pub mod fsconvert;
/// `backup` / `restore` / `image-info` (#85): the .pmimg format (head, extent
/// table, deflate blocks, SHA-256 trailer), verification and the plan/refusal
/// rules — the publish order reuses copy's (data verifies, then the GPT entry)
pub mod image;

/// `partmove schedule` — the pure half of scheduled backups (#85): the
/// `kind=schedule` definition format and validation, the task XML, next-run
/// times, the image-chain build, the full/incremental decision and the
/// retention selection. The task runs as SYSTEM, so the schedule definitions'
/// directory and file ACLs are verified before anything is trusted.
pub mod schedule;
/// the online-shrink blocker diagnosis (issue #13 stage A): which immovable
/// things — pagefile, hiberfil, shadow storage — hold the Windows shrink floor
pub mod blockers;
/// destination identity + typed confirmation before `--apply` writes, and the run log
pub mod confirm;
pub mod runlog;
/// cross-volume file moves (copy, verify, publish, delete) for split/merge (#17)
pub mod fmove;
pub mod stage;
/// `split` / `merge` (#17): plans, the journal and the step runner
pub mod splitmerge;
pub mod recluster;
/// the message language, ja or en (#64)
pub mod lang;
/// the `--json` machine interface used by the GUI (docs/json-protocol.md)
pub mod json;
