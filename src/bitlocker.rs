//! BitLocker detection and what ssdclone tells the user when it meets an encrypted volume.

/// OEM ID in the boot sector of a BitLocker volume (Windows 7 and later; also Vista's).
pub const FVE_SIGNATURE: &[u8; 8] = b"-FVE-FS-";

/// True if `boot` (a partition's first sector, read from the disk) is a BitLocker volume header.
pub fn is_encrypted(boot: &[u8]) -> bool {
    boot.get(3..11) == Some(FVE_SIGNATURE)
}

/// A BitLocker-encrypted source partition.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Encrypted {
    /// 1-based GPT entry number, as ssdclone prints it
    pub partition: u32,
    /// what manage-bde takes: "C:", a mount folder, or a volume GUID path with a trailing backslash
    pub volume: String,
}

/// What Win32_EncryptableVolume reports for a volume.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VolumeState {
    /// GetConversionStatus: 0 fully decrypted, 1 fully encrypted (also "used space only"),
    /// 2 encrypting, 3 decrypting, 4 encryption paused, 5 decryption paused
    pub conversion: u32,
    pub percent: u32,
    /// GetLockStatus
    pub locked: bool,
}

impl VolumeState {
    /// "conversion|percent|lock", as ssdclone's PowerShell query prints it.
    pub fn parse(s: &str) -> Option<VolumeState> {
        let mut it = s.trim().split('|').map(|v| v.trim().parse::<u32>().ok());
        let (conversion, percent, lock) = (it.next()??, it.next()??, it.next()??);
        if it.next().is_some() || lock > 1 {
            return None;
        }
        Some(VolumeState { conversion, percent, locked: lock == 1 })
    }
}

/// Whether --decrypt may copy this volume: only an unlocked, fully encrypted one. A locked
/// volume has no readable file system; mid-conversion the disk is part ciphertext, part
/// plaintext and BitLocker keeps rewriting it, which nothing here has been tested against.
pub fn check_decryptable(e: &Encrypted, s: &VolumeState) -> Result<(), String> {
    let (v, n, pct) = (&e.volume, e.partition, s.percent);
    if s.locked {
        return Err(format!(
            "partition #{n} ({v}) is locked: unlock it first (manage-bde -unlock {v} -RecoveryPassword <recovery key>)"
        ));
    }
    match s.conversion {
        1 => Ok(()),
        2 | 4 => Err(format!(
            "partition #{n} ({v}) is still being encrypted ({pct}%): wait until manage-bde -status {v} shows \
             \"Fully Encrypted\" (manage-bde -resume {v} if it is paused)"
        )),
        3 | 5 => Err(format!(
            "partition #{n} ({v}) is being decrypted ({pct}% still encrypted): wait until manage-bde -status {v} \
             shows \"Fully Decrypted\" (manage-bde -resume {v} if it is paused), then clone without --decrypt"
        )),
        c => Err(format!("partition #{n} ({v}) has a BitLocker header but reports conversion status {c}")),
    }
}

/// Whether BitLocker has settled on this volume: not mid-conversion, where it keeps rewriting
/// the disk (ssdclone copies a settled one raw). `v` names the volume in the message.
pub fn check_stable(v: &str, s: &VolumeState) -> Result<(), String> {
    match s.conversion {
        0 | 1 => Ok(()),
        c => Err(converting(v, c, s.percent)),
    }
}

/// Why partmove does not move a BitLocker partition while Windows runs, and what to do
/// instead. BitLocker's driver (fvevol) guards the disk range of an encrypted volume: raw
/// writes into it fail (metadata blocks, a locked volume) or are silently dropped (the
/// volume header), even with the volume locked and dismounted or the partition retyped —
/// seen in the VMware test. The PreOS image runs without fvevol, so it can.
pub fn move_refusal(v: &str) -> String {
    crate::tr!(
        "{v} は BitLocker で暗号化されているため、Windows の実行中は移動できません (Windows の BitLocker ドライバが、暗号化ボリュームの領域への直接の書き込みを止めます)。\
         パーティションの移動を起動時実行で行えば (partmove move <ディスク> <パーティション> --to/--by … --preos、GUI では「パーティションを移動」→「再起動して実行」)、暗号化したまま移動できます。\
         または先に解除してください: manage-bde -off {v} を実行し、manage-bde -status {v} が「暗号化は完全に解除されています」になるまで待つ",
        "{v} is encrypted with BitLocker, so it cannot be moved while Windows runs (the Windows BitLocker driver stops direct writes into an encrypted volume's range). \
         Moved as a boot-time run (partmove move <disk> <partition> --to/--by … --preos; in the GUI \"Move partition\" -> \"Restart and run\"), it moves still encrypted. \
         Or decrypt it first: run manage-bde -off {v} and wait until manage-bde -status {v} shows \"Fully Decrypted\""
    )
}

/// Why the running Windows' encrypted volume is not queued for PreOS while its protectors
/// are on: the boot after the move must unlock it without asking (TPM protectors are
/// sealed to the boot state, a password one would wait at the prompt). Suspending them is
/// the user's call; partmove never does it.
pub fn protection_refusal(v: &str) -> String {
    crate::tr!(
        "{v} の BitLocker の保護が有効です。移動のあとの起動で回復キーを求められないように、先に保護を一時停止してください: \
         manage-bde -protectors -disable {v} -RebootCount 2 (2 回の再起動のあと Windows が自動で保護を戻します。\
         回復キーは manage-bde -protectors -get {v} で控えておいてください)",
        "BitLocker protection is on for {v}. So that the boot after the move does not ask for the recovery key, suspend it first: \
         manage-bde -protectors -disable {v} -RebootCount 2 (Windows turns protection back on by itself after 2 restarts; \
         note down the recovery key with manage-bde -protectors -get {v})"
    )
}

/// Unlocked, and not mid-conversion: what Windows needs to shrink / extend a BitLocker volume
/// in place (Resize-Partition works on an unlocked one like on plain NTFS), and what a PreOS
/// move needs before it is reserved. The lock comes first: a locked volume reports conversion
/// status 0xFFFFFFFF, which check_stable alone calls unknown.
pub fn check_unlocked_stable(v: &str, s: &VolumeState) -> Result<(), String> {
    if s.locked {
        return Err(crate::tr!(
            "{v} の BitLocker がロックされています。ロックを解除してください (manage-bde -unlock {v} -RecoveryPassword <回復キー>)",
            "{v} is locked by BitLocker; unlock it (manage-bde -unlock {v} -RecoveryPassword <recovery key>)"
        ));
    }
    check_stable(v, s)
}

fn converting(v: &str, c: u32, pct: u32) -> String {
    match c {
        2 | 4 => crate::tr!(
            "{v} は BitLocker で暗号化している途中です ({pct}%)。manage-bde -status {v} が「完全に暗号化されています」になるまで待ってください (一時停止中なら manage-bde -resume {v})",
            "{v} is being encrypted by BitLocker ({pct}%); wait until manage-bde -status {v} shows \"Fully Encrypted\" (if paused, manage-bde -resume {v})"
        ),
        3 | 5 => crate::tr!(
            "{v} は BitLocker を解除している途中です (残り {pct}%)。manage-bde -status {v} が「暗号化は完全に解除されています」になるまで待ってください (一時停止中なら manage-bde -resume {v})",
            "{v} is being decrypted by BitLocker ({pct}% left); wait until manage-bde -status {v} shows \"Fully Decrypted\" (if paused, manage-bde -resume {v})"
        ),
        c => crate::tr!("{v} の BitLocker の変換状態が不明です ({c})", "{v} has an unknown BitLocker conversion status ({c})"),
    }
}

/// Printed before and after a --decrypt clone.
pub fn decrypt_warning(parts: &[Encrypted]) -> String {
    let list = parts.iter().map(|p| format!("#{} ({})", p.partition, p.volume)).collect::<Vec<_>>().join(", ");
    let mut m = vec![
        format!("WARNING: --decrypt: BitLocker partition(s) {list} are written to the target UNENCRYPTED."),
        "  Anyone who gets the new disk can read them until BitLocker is turned back on there.".into(),
        "  After booting from the new disk, run (or Settings > Device encryption > On):".into(),
    ];
    m.extend(parts.iter().map(|p| format!("    manage-bde -on {} -RecoveryPassword", p.volume)));
    m.push("  Until then keep the new disk safe, and wipe it if you do not use it.".into());
    m.join("\n")
}

/// What ssdclone says about the BitLocker volumes it copies as they are (raw, still encrypted).
pub fn kept_note(parts: &[Encrypted]) -> String {
    let list = parts.iter().map(|p| format!("#{} ({})", p.partition, p.volume)).collect::<Vec<_>>().join(", ");
    [
        format!("BitLocker partition(s) {list} are copied whole and stay encrypted (same keys and recovery key)."),
        "  Each is locked (dismounted) while it is copied. On the new disk it unlocks as before; if Windows".into(),
        "  asks, use its password or recovery key (manage-bde -protectors -get <volume> shows the key's ID).".into(),
    ]
    .join("\n")
}

/// The refusal for the running Windows' BitLocker volume: how to decrypt, clone and re-encrypt.
pub fn refusal(parts: &[Encrypted], src: u32, dst: u32) -> String {
    let list = parts.iter().map(|p| format!("#{} ({})", p.partition, p.volume)).collect::<Vec<_>>().join(", ");
    let each = |cmd: &str| parts.iter().map(|p| format!("       manage-bde {cmd} {}", p.volume)).collect::<Vec<_>>();
    let (s, are) = if parts.len() == 1 { ("", "is") } else { ("s", "are") };
    let mut m = vec![
        format!("partition{s} {list} {are} BitLocker-encrypted and in use by the running Windows: ssdclone copies"),
        "other BitLocker volumes as they are (encrypted, locked while copied), but this one cannot be locked,".into(),
        "and a raw copy of it while Windows writes to it would be torn.".into(),
        "To clone this disk:".into(),
        "  1. check the state of every volume:".into(),
        "       manage-bde -status".into(),
        "  2. back up the recovery key and keep it somewhere other than this disk".into(),
        "     (Device encryption with a Microsoft account also keeps it at https://aka.ms/myrecoverykey):".into(),
    ];
    m.extend(each("-protectors -get"));
    m.extend([
        "  3. turn BitLocker off and wait until manage-bde -status shows \"Fully Decrypted\"".into(),
        "     (it runs in the background and can take hours; Settings > Device encryption > Off does the same):".into(),
    ]);
    m.extend(each("-off"));
    m.extend([
        "  4. clone:".into(),
        format!("       ssdclone clone {src} {dst} --apply"),
        "  5. boot from the new disk, turn BitLocker back on and back up the new recovery key".into(),
        "     (Settings > Device encryption > On does the same):".into(),
    ]);
    m.extend(each("-on").into_iter().map(|l| l + " -RecoveryPassword"));
    m.push("     The old disk stays decrypted: wipe it or re-encrypt it before you reuse or dispose of it.".into());
    m.extend([
        "Or, without decrypting the old disk: unlock the volumes and add --decrypt. ssdclone then copies".into(),
        "them from a VSS snapshot as plain NTFS, so the new disk holds them UNENCRYPTED until you turn".into(),
        "BitLocker on there (step 5).".into(),
    ]);
    m.join("\n")
}
