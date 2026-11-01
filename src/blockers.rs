//! What keeps Windows from shrinking a volume as far as asked — the immovable
//! things a failed `Get-PartitionSupportedSize` floor points at (issue #13
//! stage A, オンライン支援). Win32-free: the CLI fills [Facts] from win.rs /
//! vss.rs queries, and [checks] turns them into pre-check rows, each carrying
//! the remedy that removes it as the check's action. The rows only tell the
//! user what to do — nothing here runs a remedy.
//!
//! Not diagnosed: which file sits at the floor ("the last unmovable file").
//! Windows only logs its shrink analysis (Defrag events) while a shrink
//! actually runs, and the highest-LCN file is not reliably the one that holds
//! the floor — so when no known blocker is found, `blocker_other` says so
//! instead of guessing.

use crate::alloc::{Action, Check, Status};
use crate::pagefile;

fn gib(v: u64) -> String {
    format!("{:.2} GiB", v as f64 / (1u64 << 30) as f64)
}

/// The hiberfil.sys on a volume, as the CLI found it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Hiberfil {
    /// absent — or never looked at (a letterless volume cannot be asked by path)
    Absent,
    /// a hiberfil.sys at the volume root, `bytes` long; `live` when it holds a
    /// resumable image (another Windows hibernated into it, or a fast-startup
    /// session) — resizing underneath it would corrupt the resume
    Present { letter: String, bytes: u64, live: bool },
    /// the file exists but cannot be read, so `live` is unknown; `bytes` when
    /// at least its attributes could be read
    Unreadable { letter: String, bytes: Option<u64> },
}

/// The VSS diff areas physically hosted on the volume — what
/// `vssadmin list shadowstorage /for=<vol>` calls "Shadow Copy Storage space",
/// gathered through the VSS management COM interfaces.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ShadowStorage {
    /// shadow copies (restore points) whose diff data lives on this volume
    pub snapshots: usize,
    /// diff-area bytes in use on the volume
    pub used: u64,
    /// diff-area bytes currently allocated there
    pub allocated: u64,
    /// the diff-area cap ("Maximum Shadow Copy Storage space")
    pub maximum: u64,
}

/// Host facts about what can hold an online shrink back on one volume.
/// `Err`/`None` fields mean the host could not answer: the checks then say so
/// instead of guessing.
#[derive(Clone, Debug)]
pub struct Facts {
    /// \\?\Volume{guid} of the volume — the id `DeleteShadows` actions carry
    pub volume: String,
    /// the volume's drive letters, upper-cased ("D:")
    pub letters: Vec<String>,
    /// the running Windows' own drive letter — the hibernation remedy only
    /// exists on that volume (another Windows' hiberfil has no button)
    pub system_drive: String,
    /// pagefile.rs's answer for this volume's letters; Err when the PagingFiles
    /// / Win32_PageFileUsage query itself failed
    pub pagefile: Result<pagefile::State, String>,
    /// bytes in use by pagefiles on this volume (Win32_PageFileUsage), when known
    pub pagefile_bytes: Option<u64>,
    /// hiberfil.sys on the volume
    pub hiberfil: Hiberfil,
    /// shadow storage hosted on the volume
    pub shadow: Result<ShadowStorage, String>,
}

/// The remedy the shrink check's fix text points at, shared by allocate and
/// resize: removing a blocker only *may* lower the floor — NTFS metadata the
/// diagnosis cannot see can still hold it.
/// A Display value, not a &str, so callers' `{}` picks the language at format time.
pub const REMEDY_HINT: RemedyHint = RemedyHint;

pub struct RemedyHint;

impl std::fmt::Display for RemedyHint {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(crate::lang::t(
            "下の一覧の移動できないものを取り除くと、縮められる量が増えることがあります (取り除いたらもう一度チェックします)",
            "removing the immovable items listed below may let it shrink further (check again after removing them)",
        ))
    }
}

fn pagefile_check(f: &Facts) -> Option<Check> {
    match &f.pagefile {
        Err(e) => Some(Check::new(
            "blocker_pagefile",
            Status::Warn,
            crate::lang::t("ページファイル", "Pagefile"),
            crate::tr!("ページファイルの設定を読めませんでした ({e})", "could not read the pagefile settings ({e})"),
        )),
        Ok(pagefile::State::Clear) => None,
        // off the config but still in use: the pending reboot releases it
        Ok(pagefile::State::RebootPending(ls)) => Some(
            Check::new(
                "blocker_pagefile",
                Status::Fail,
                crate::lang::t("ページファイル", "Pagefile"),
                crate::tr!(
                    "{} に使用中のページファイルがあります{}。設定からは外れていますが再起動するまでは残り、移動できないファイルとして縮小を止めています",
                    "{} hold(s) a pagefile in use{}. It is no longer configured, but stays until Windows restarts and blocks the shrink as an immovable file",
                    ls.join(", "),
                    f.pagefile_bytes.map(|b| crate::tr!(" (使用中 {})", " ({} in use)", gib(b))).unwrap_or_default(),
                ),
            )
            .fix(crate::lang::t("Windows を再起動してから、もう一度チェックしてください", "restart Windows, then check again"))
            .action(Action::Reboot),
        ),
        Ok(pagefile::State::Configured(ls)) => {
            let in_use = f.pagefile_bytes.is_some_and(|b| b > 0);
            let what = if in_use {
                crate::tr!("使用中のページファイル (約 {})", "a pagefile in use (about {})", gib(f.pagefile_bytes.unwrap()))
            } else {
                crate::lang::t("ページファイル (次の起動からここに作られます)", "a pagefile (created here from the next boot)").to_string()
            };
            Some(
                Check::new(
                    "blocker_pagefile",
                    Status::Fail,
                    crate::lang::t("ページファイル", "Pagefile"),
                    crate::tr!(
                        "{} に{what}。開かれているページファイルは移動できず、縮小を止めています",
                        "{} hold(s) {what}; an open pagefile cannot be moved and blocks the shrink",
                        ls.join(", ")
                    ),
                )
                .fix(crate::tr!(
                    "ページファイルを {0} へ移して Windows を再起動してください (GUI では下のボタン、コマンドでは partmove pagefile --off {1} --apply)",
                    "move the pagefile to {0} and restart Windows (in the GUI the button below, on the command line partmove pagefile --off {1} --apply)",
                    f.system_drive,
                    ls.join(" --off "),
                ))
                .action(Action::PagefileOff(ls.clone())),
            )
        }
    }
}

fn hibernate_off_fix() -> &'static str {
    crate::lang::t(
        "休止状態を無効にして hiberfil.sys を削除してください (高速スタートアップも無効になります。GUI では下のボタン、コマンドでは partmove hibernate --off --apply)",
        "turn hibernation off and delete hiberfil.sys (this also turns Fast Startup off; in the GUI the button below, on the command line partmove hibernate --off --apply)",
    )
}

fn other_windows_hiber_fix() -> &'static str {
    crate::lang::t(
        "その Windows で休止状態を無効にするか、hiberfil.sys を削除してください",
        "turn hibernation off in that Windows, or delete hiberfil.sys",
    )
}

fn hiberfil_check(f: &Facts) -> Option<Check> {
    let on_system = |letter: &str| letter.eq_ignore_ascii_case(&f.system_drive);
    let size = |b: Option<u64>| b.map(|b| format!(" ({})", gib(b))).unwrap_or_default();
    match &f.hiberfil {
        Hiberfil::Absent => None,
        Hiberfil::Present { letter, bytes, live } => {
            let file = format!("{letter}\\hiberfil.sys ({})", gib(*bytes));
            let (what, fix, action) = if on_system(letter) {
                (
                    crate::tr!(
                        "{file} は実行中の Windows の休止状態用ファイルで、縮小を止めています",
                        "{file} is the running Windows' hibernation file and blocks the shrink"
                    ),
                    hibernate_off_fix().to_string(),
                    Some(Action::HibernateOff),
                )
            } else if *live {
                (
                    crate::tr!("{file} に別の Windows の休止イメージがあります", "{file} holds another Windows' hibernation image"),
                    crate::lang::t(
                        "その Windows を起動して完全にシャットダウンするか、休止状態を無効にしてください",
                        "boot that Windows and shut it down fully, or turn its hibernation off",
                    )
                    .to_string(),
                    None,
                )
            } else {
                (
                    crate::tr!(
                        "{file} は別の Windows が置いた休止状態ファイルです (休止中のイメージではありません)",
                        "{file} is a hibernation file left by another Windows (not a hibernated image)"
                    ),
                    other_windows_hiber_fix().to_string(),
                    None,
                )
            };
            let c = Check::new("blocker_hibernation", Status::Fail, crate::lang::t("休止状態ファイル", "Hibernation file"), what).fix(fix);
            Some(match action {
                Some(a) => c.action(a),
                None => c,
            })
        }
        Hiberfil::Unreadable { letter, bytes } => {
            let c = Check::new(
                "blocker_hibernation",
                Status::Fail,
                crate::lang::t("休止状態ファイル", "Hibernation file"),
                crate::tr!(
                    "{letter}\\hiberfil.sys{} を読めません。使用中の休止状態ファイルと思われ、縮小を止めています",
                    "{letter}\\hiberfil.sys{} cannot be read; it is likely a hibernation file in use and blocks the shrink",
                    size(*bytes)
                ),
            );
            Some(if on_system(letter) {
                c.fix(hibernate_off_fix()).action(Action::HibernateOff)
            } else {
                c.fix(other_windows_hiber_fix())
            })
        }
    }
}

fn shadow_check(f: &Facts) -> Option<Check> {
    match &f.shadow {
        Ok(s) if s.snapshots == 0 && s.allocated == 0 => None,
        Ok(s) => {
            let name = f.letters.first().cloned().unwrap_or_else(|| f.volume.clone());
            Some(
                Check::new(
                    "blocker_shadow",
                    Status::Fail,
                    crate::lang::t("復元ポイント (シャドウ コピー)", "Restore points (shadow copies)"),
                    crate::tr!(
                        "このボリュームにシステムの復元ポイントの記憶域があります ({} 個、使用中 {} / 上限 {})。記憶域のファイルは移動できません",
                        "this volume holds system restore point storage ({} snapshot(s), {} used / limit {}); the storage files cannot be moved",
                        s.snapshots,
                        gib(s.used),
                        if s.maximum == u64::MAX { crate::lang::t("なし", "none").to_string() } else { gib(s.maximum) },
                    ),
                )
                .fix(crate::tr!(
                    "このボリュームの復元ポイントをすべて削除してください — 削除した復元ポイントは元に戻せません (GUI では下のボタン、コマンドでは partmove shadows --delete {name} --apply)",
                    "delete all restore points of this volume — deleted restore points cannot be brought back (in the GUI the button below, on the command line partmove shadows --delete {name} --apply)"
                ))
                .action(Action::DeleteShadows(f.volume.clone())),
            )
        }
        Err(e) => Some(
            Check::new(
                "blocker_shadow",
                Status::Warn,
                crate::lang::t("復元ポイント (シャドウ コピー)", "Restore points (shadow copies)"),
                crate::tr!("復元ポイントの記憶域を確認できませんでした ({e})", "could not check the restore point storage ({e})"),
            )
            .fix(crate::lang::t(
                "このボリュームに復元ポイントがあるなら、それらを削除すると縮められる量が増えることがあります",
                "if this volume has restore points, deleting them may let it shrink further",
            )),
        ),
    }
}

/// The blocker rows for a failed shrink floor: one per immovable thing found
/// on the volume, each with its size and the remedy that removes it (offered,
/// never run). Ends with the reserved stage-B note (オフライン). When nothing
/// known is found, `blocker_other` says the diagnosis could not name the file
/// — it is skipped, not guessed.
pub fn checks(f: &Facts) -> Vec<Check> {
    let mut v = Vec::new();
    if let Some(c) = pagefile_check(f) {
        v.push(c);
    }
    if let Some(c) = hiberfil_check(f) {
        v.push(c);
    }
    if let Some(c) = shadow_check(f) {
        v.push(c);
    }
    if matches!(f.pagefile, Ok(pagefile::State::Clear))
        && matches!(f.hiberfil, Hiberfil::Absent)
        && matches!(&f.shadow, Ok(s) if s.snapshots == 0 && s.allocated == 0)
    {
        v.push(
            Check::new(
                "blocker_other",
                Status::Warn,
                crate::lang::t("移動できないファイル", "Immovable files"),
                crate::lang::t(
                    "ページファイル・休止状態・復元ポイントのどれも見つかりませんでした。NTFS のメタデータ (MFT・$LogFile など) やそのほかの移動できないファイルが縮小を止めています",
                    "no pagefile, hibernation file or restore points were found; NTFS metadata (the MFT, $LogFile and so on) or other immovable files block the shrink",
                ),
            )
            .fix(crate::lang::t(
                "どのファイルが残っているかは特定できません。要求サイズを上げて試してください (オフラインでのさらなる縮小は今後対応予定です)",
                "which files remain cannot be told; try a larger size (shrinking further offline is planned)",
            )),
        );
    }
    // the future stage-B "オフラインなら Y まで" line: only the note for now
    v.push(Check::new(
        "shrink_offline",
        Status::Warn,
        crate::lang::t("オフラインでの縮小", "Offline shrink"),
        crate::lang::t(
            "移動できないファイルの先まで縮めるには NTFS を直接操作するオフライン処理が要ります。今後対応予定です (issue #13 後半)",
            "shrinking past immovable files needs offline processing that works on the NTFS directly; planned (second half of issue #13)",
        ),
    ));
    v
}

#[cfg(test)]
mod tests {
    use super::*;
    use pagefile::State;

    fn facts() -> Facts {
        Facts {
            volume: "\\\\?\\Volume{11111111-2222-3333-4444-555555555555}".into(),
            letters: vec!["D:".into()],
            system_drive: "C:".into(),
            pagefile: Ok(State::Clear),
            pagefile_bytes: None,
            hiberfil: Hiberfil::Absent,
            shadow: Ok(ShadowStorage::default()),
        }
    }

    fn by_id(v: Vec<Check>, id: &str) -> Check {
        match v.iter().find(|c| c.id == id) {
            Some(c) => c.clone(),
            None => panic!("no {id} check in {v:?}"),
        }
    }

    #[test]
    fn clear_facts_get_the_unknown_row_and_the_offline_note() {
        let v = checks(&facts());
        assert_eq!(v.len(), 2);
        assert_eq!(v[0].id, "blocker_other");
        assert_eq!(v[0].status, Status::Warn);
        assert_eq!(v[1].id, "shrink_offline");
        assert!(v.iter().all(|c| c.action.is_none()));
    }

    #[test]
    fn pagefile_in_use_lists_size_and_the_off_action() {
        let mut f = facts();
        f.pagefile = Ok(State::Configured(vec!["D:".into()]));
        f.pagefile_bytes = Some(4 << 30);
        let c = by_id(checks(&f), "blocker_pagefile");
        assert_eq!(c.status, Status::Fail);
        assert!(c.detail.contains("4.00 GiB"), "{}", c.detail);
        assert_eq!(c.action, Some(Action::PagefileOff(vec!["D:".into()])));
    }

    #[test]
    fn pagefile_pending_asks_for_a_reboot() {
        let mut f = facts();
        f.pagefile = Ok(State::RebootPending(vec!["D:".into()]));
        let c = by_id(checks(&f), "blocker_pagefile");
        assert_eq!(c.action, Some(Action::Reboot));
    }

    #[test]
    fn pagefile_query_failure_warns_without_action() {
        let mut f = facts();
        f.pagefile = Err("access denied".into());
        let c = by_id(checks(&f), "blocker_pagefile");
        assert_eq!(c.status, Status::Warn);
        assert_eq!(c.action, None);
        assert!(checks(&f).iter().all(|c| c.id != "blocker_other"));
    }

    #[test]
    fn hiberfil_on_the_system_drive_offers_hibernate_off() {
        let mut f = facts();
        f.letters = vec!["C:".into()];
        f.hiberfil = Hiberfil::Present { letter: "C:".into(), bytes: 8 << 30, live: false };
        let c = by_id(checks(&f), "blocker_hibernation");
        assert_eq!(c.action, Some(Action::HibernateOff));
        assert!(c.detail.contains("8.00 GiB"), "{}", c.detail);
    }

    #[test]
    fn hiberfil_on_another_volume_has_no_button() {
        let mut f = facts();
        f.hiberfil = Hiberfil::Present { letter: "D:".into(), bytes: 8 << 30, live: true };
        let c = by_id(checks(&f), "blocker_hibernation");
        assert_eq!(c.action, None);
        assert!(c.detail.contains("休止イメージ"));
        // unreadable on a non-system volume: guidance only, no button
        f.hiberfil = Hiberfil::Unreadable { letter: "D:".into(), bytes: Some(8 << 30) };
        let c = by_id(checks(&f), "blocker_hibernation");
        assert_eq!(c.action, None);
        assert!(c.detail.contains("読めません"));
    }

    #[test]
    fn hiberfil_unreadable_on_system_still_offers_the_action() {
        let mut f = facts();
        f.letters = vec!["C:".into()];
        f.hiberfil = Hiberfil::Unreadable { letter: "C:".into(), bytes: None };
        let c = by_id(checks(&f), "blocker_hibernation");
        assert_eq!(c.action, Some(Action::HibernateOff));
    }

    #[test]
    fn shadow_storage_lists_the_destructive_delete() {
        let mut f = facts();
        f.shadow = Ok(ShadowStorage { snapshots: 3, used: 5 << 30, allocated: 8 << 30, maximum: 16 << 30 });
        let c = by_id(checks(&f), "blocker_shadow");
        assert_eq!(c.status, Status::Fail);
        assert!(c.detail.contains("3 個"), "{}", c.detail);
        assert!(c.fix.contains("元に戻せません"), "the delete warning must be explicit: {}", c.fix);
        assert_eq!(
            c.action,
            Some(Action::DeleteShadows("\\\\?\\Volume{11111111-2222-3333-4444-555555555555}".into()))
        );
    }

    #[test]
    fn shadow_empty_emits_nothing() {
        let mut f = facts();
        f.shadow = Ok(ShadowStorage { snapshots: 0, used: 0, allocated: 1 << 30, maximum: 16 << 30 });
        // allocated>0 alone still blocks: an empty association reserves room
        assert!(checks(&f).iter().any(|c| c.id == "blocker_shadow"));
        f.shadow = Ok(ShadowStorage::default());
        assert!(checks(&f).iter().all(|c| c.id != "blocker_shadow"));
    }

    #[test]
    fn shadow_query_failure_warns_without_action() {
        let mut f = facts();
        f.shadow = Err("access denied".into());
        let c = by_id(checks(&f), "blocker_shadow");
        assert_eq!(c.status, Status::Warn);
        assert_eq!(c.action, None);
        // and it is not "nothing found": the unknown row stays away
        assert!(checks(&f).iter().all(|c| c.id != "blocker_other"));
    }

    #[test]
    fn no_unknown_row_when_any_blocker_is_listed() {
        let mut f = facts();
        f.pagefile = Ok(State::Configured(vec!["D:".into()]));
        assert!(checks(&f).iter().all(|c| c.id != "blocker_other"));
        // but the offline note is always last
        assert_eq!(checks(&f).last().unwrap().id, "shrink_offline");
    }
}
