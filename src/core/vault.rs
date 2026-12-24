use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::crypto;
use crate::error::{Error, Result};
use crate::store::{atomic_write, now_ts};

pub const DEFAULT_M: u32 = 65536;
pub const DEFAULT_T: u32 = 3;
pub const DEFAULT_P: u32 = 4;
const SLOT_AAD: &[u8] = b"xvault-keyslot-v1";

/// 主口令的索引文件名（历史名，保持兼容，不做迁移）。
pub const PRIMARY_INDEX: &str = "index.enc";

/// 库目录里的小指针：告诉程序索引文件在哪个目录。
/// 只有把索引挪出库目录时才会写它；没这个文件就表示"索引就在库目录里"。
const META_POINTER: &str = "meta.json";

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct KdfParams {
    pub algo: String,
    pub m_cost: u32,
    pub t_cost: u32,
    pub p_cost: u32,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct KeySlot {
    pub id: String,
    pub kind: String,
    pub label: String,
    /// 这个空间是什么时候建的（旧库没有该字段，按 0 = 未知处理）。
    #[serde(default)]
    pub created_at: i64,
    pub kdf: KdfParams,
    pub salt: String,
    pub nonce: String,
    pub wrapped: String,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct VaultFile {
    pub format: String,
    pub version: u32,
    pub vault_id: String,
    pub created_at: i64,
    pub keyslots: Vec<KeySlot>,
}

/// 解开一个口令之后拿到的东西：数据密钥 + 它对应的索引文件。
///
/// 两个口令各自封装**不同的** DEK，因此各自的索引（文件名、目录树、内容）互不可见：
/// 主口令看到 `index.enc`，第二口令看到 `index-<slot>.enc`。
pub struct Unlocked {
    pub dek: Zeroizing<[u8; 32]>,
    /// 该口令对应的索引文件名（不含目录）。
    pub index_file: String,
}

fn b64e(b: &[u8]) -> String {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD.encode(b)
}

fn b64d(s: &str) -> Result<Vec<u8>> {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD
        .decode(s)
        .map_err(|_| Error::Corrupt)
}

fn slot_aad(id: &str) -> Vec<u8> {
    let mut v = SLOT_AAD.to_vec();
    v.extend_from_slice(id.as_bytes());
    v
}

pub fn exists(root: &Path) -> bool {
    root.join("vault.json").exists()
}

pub fn read_header(root: &Path) -> Result<VaultFile> {
    let raw = fs::read(root.join("vault.json")).map_err(|_| Error::Msg("找不到保险库".into()))?;
    let vf: VaultFile = serde_json::from_slice(&raw)?;
    if vf.format != "xvault" {
        return Err(Error::Msg("不是有效的保险库文件".into()));
    }
    Ok(vf)
}

/// 索引目录指针的内容。`vault_id` 用来防止把 A 库的索引配到 B 库上。
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct MetaPointer {
    pub index_dir: String,
    #[serde(default)]
    pub vault_id: String,
    pub moved_at: i64,
}

pub fn meta_pointer_path(root: &Path) -> PathBuf {
    root.join(META_POINTER)
}

/// 解析索引目录。
///
/// 没有 `meta.json` → 索引就在库目录里（老布局，默认行为）。
/// 有指针 → 校验它确实指向本库（vault_id 对得上）且目录存在。
pub fn meta_dir(root: &Path) -> Result<PathBuf> {
    let p = meta_pointer_path(root);
    if !p.exists() {
        return Ok(root.to_path_buf());
    }
    let raw = fs::read(&p)?;
    let ptr: MetaPointer =
        serde_json::from_slice(&raw).map_err(|_| Error::Msg("meta.json 内容损坏".into()))?;
    let vf = read_header(root)?;
    if !ptr.vault_id.is_empty() && ptr.vault_id != vf.vault_id {
        return Err(Error::Msg(
            "meta.json 指向的索引目录属于另一个库，已拒绝打开（避免把两套数据配错）".into(),
        ));
    }
    let dir = PathBuf::from(ptr.index_dir.trim());
    if dir.as_os_str().is_empty() {
        return Ok(root.to_path_buf());
    }
    if !dir.is_dir() {
        return Err(Error::Msg(format!(
            "索引目录不存在：{}。换机或恢复时请先把该目录拷回本机，或在设置里「取消索引分离」后重新指定。",
            dir.display()
        )));
    }
    Ok(dir)
}

/// 本库全部索引文件名（主索引 + 各口令自己的索引）。
fn index_names(root: &Path) -> Result<Vec<String>> {
    let vf = read_header(root)?;
    let mut out = vec![PRIMARY_INDEX.to_string()];
    for (i, slot) in vf.keyslots.iter().enumerate() {
        if i > 0 {
            out.push(format!("index-{}.enc", slot.id));
        }
    }
    Ok(out)
}

/// 本库当前实际存在的索引文件（含目录）。
pub fn index_files(root: &Path) -> Result<Vec<PathBuf>> {
    let meta = meta_dir(root)?;
    let mut out = Vec::new();
    for name in index_names(root)? {
        let p = meta.join(&name);
        if p.exists() {
            out.push(p);
        }
    }
    Ok(out)
}

fn move_file(src: &Path, dst: &Path) -> Result<()> {
    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent)?;
    }
    match fs::rename(src, dst) {
        Ok(()) => Ok(()),
        // 跨盘 rename 在 Windows 上会失败，退回"复制 + 删源"
        Err(_) => {
            fs::copy(src, dst)?;
            fs::remove_file(src)?;
            Ok(())
        }
    }
}

/// 把索引文件搬到 `target`（`None` = 搬回库目录，即取消分离）。
///
/// 只搬本库自己的索引，不碰目标目录里的其它文件；目标里已有同名索引时直接拒绝，
/// 避免覆盖别人的索引。
pub fn move_index(root: &Path, target: Option<&Path>) -> Result<(usize, PathBuf)> {
    let cur = meta_dir(root)?;
    let dst = target
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| root.to_path_buf());
    let same = match (fs::canonicalize(&dst), fs::canonicalize(&cur)) {
        (Ok(a), Ok(b)) => a == b,
        _ => dst == cur,
    };
    if same {
        // 目录没变，顺手把指针补对/删掉，让状态自洽
        if dst == root {
            let _ = fs::remove_file(meta_pointer_path(root));
        } else {
            write_pointer(root, &dst)?;
        }
        return Ok((0, dst));
    }

    let blobs = root.join("blobs");
    let canon_root = fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let canon_blobs = fs::canonicalize(&blobs).unwrap_or_else(|_| blobs.clone());
    let canon_dst = fs::canonicalize(&dst).unwrap_or_else(|_| dst.clone());
    if canon_dst.starts_with(&canon_blobs) {
        return Err(Error::Msg("索引目录不能放在 blobs 里面".into()));
    }
    if canon_dst.starts_with(&canon_root) && dst != root {
        return Err(Error::Msg(
            "索引目录不能放在库目录内部；要么就在库目录里（取消分离），要么放到别的盘/目录".into(),
        ));
    }
    fs::create_dir_all(&dst)?;

    let names = index_names(root)?;
    for name in &names {
        let p = dst.join(name);
        if p.exists() {
            return Err(Error::Msg(format!(
                "目标目录里已有 {}；请换一个空目录，或先处理掉那边的同名文件",
                name
            )));
        }
    }

    let mut moved = 0usize;
    for name in &names {
        let src = cur.join(name);
        if src.exists() {
            move_file(&src, &dst.join(name))?;
            moved += 1;
        }
    }

    if dst == root {
        let _ = fs::remove_file(meta_pointer_path(root));
    } else {
        write_pointer(root, &dst)?;
    }
    Ok((moved, dst))
}

fn write_pointer(root: &Path, dir: &Path) -> Result<()> {
    let vf = read_header(root)?;
    let ptr = MetaPointer {
        index_dir: dir.display().to_string(),
        vault_id: vf.vault_id,
        moved_at: now_ts(),
    };
    atomic_write(&meta_pointer_path(root), &serde_json::to_vec_pretty(&ptr)?)
}

/// 用指定 id 包一个 keyslot。改密码时复用原 id，索引文件名才不会漂移。
fn make_slot(id: Option<String>, kind: &str, label: &str, secret: &str, dek: &[u8]) -> Result<KeySlot> {
    let id = id.unwrap_or_else(|| uuid::Uuid::new_v4().simple().to_string());
    let salt = crypto::random_bytes(16);
    let kek = crypto::derive_key(secret, &salt, DEFAULT_M, DEFAULT_T, DEFAULT_P)?;
    let nonce = crypto::random_bytes(crypto::NONCE_LEN);
    let wrapped = crypto::aead_encrypt(&kek[..], &nonce, &slot_aad(&id), dek)?;
    Ok(KeySlot {
        id,
        kind: kind.into(),
        label: label.into(),
        created_at: now_ts(),
        kdf: KdfParams {
            algo: "argon2id".into(),
            m_cost: DEFAULT_M,
            t_cost: DEFAULT_T,
            p_cost: DEFAULT_P,
        },
        salt: b64e(&salt),
        nonce: b64e(&nonce),
        wrapped: b64e(&wrapped),
    })
}

/// 试一个 slot，成功返回它封装的 DEK。
fn try_slot(slot: &KeySlot, password: &str) -> Option<Zeroizing<[u8; 32]>> {
    let salt = b64d(&slot.salt).ok()?;
    let kek = crypto::derive_key(
        password,
        &salt,
        slot.kdf.m_cost,
        slot.kdf.t_cost,
        slot.kdf.p_cost,
    )
    .ok()?;
    let nonce = b64d(&slot.nonce).ok()?;
    let wrapped = b64d(&slot.wrapped).ok()?;
    let plain = crypto::aead_decrypt(&kek[..], &nonce, &slot_aad(&slot.id), &wrapped).ok()?;
    if plain.len() != 32 {
        return None;
    }
    let mut k = Zeroizing::new([0u8; 32]);
    k.copy_from_slice(&plain[..]);
    Some(k)
}

/// 口令只要求非空：不限制长度、字符种类等复杂度，想用什么就用什么。
fn check_password(password: &str) -> Result<()> {
    if password.trim().is_empty() {
        return Err(Error::Msg("密码不能为空".into()));
    }
    Ok(())
}

/// 建库。`second` 非空时额外建一个**独立**的隐藏库：另一套 DEK、另一套索引，
/// 两个口令互相看不到对方的内容。
pub fn create(root: &Path, password: &str, second: Option<&str>) -> Result<()> {
    if exists(root) {
        return Err(Error::Msg(
            "该位置已经有一个保险库了。要打开它，请点下面的「打开已有保险库…」".into(),
        ));
    }
    check_password(password)?;
    fs::create_dir_all(root.join("blobs"))?;

    let dek = crypto::random_key();
    let mut keyslots = vec![make_slot(None, "password", "主空间", password, &dek[..])?];

    if let Some(second) = second.filter(|s| !s.trim().is_empty()) {
        check_password(second)?;
        if second == password {
            return Err(Error::Msg("新空间口令不能和主口令相同".into()));
        }
        // 关键：第二个 slot 封装的是**另一个** DEK，而不是同一个。
        // 共用 DEK 就变成"两个密码进同一个库"，跟隐藏库完全不是一回事。
        let dek2 = crypto::random_key();
        keyslots.push(make_slot(None, "password", "额外空间", second, &dek2[..])?);
    }

    let vf = VaultFile {
        format: "xvault".into(),
        version: 2,
        vault_id: uuid::Uuid::new_v4().simple().to_string(),
        created_at: now_ts(),
        keyslots,
    };
    atomic_write(&root.join("vault.json"), &serde_json::to_vec_pretty(&vf)?)?;
    Ok(())
}

/// 只用主口令拿 DEK（测试与内部使用）。
pub fn unlock(root: &Path, password: &str) -> Result<Zeroizing<[u8; 32]>> {
    Ok(unlock_full(root, password)?.dek)
}

/// 解开口令，并告诉调用方该用哪个索引文件。
///
/// 第一个 keyslot 恒为 `index.enc`（兼容老库），其余各用自己的 `index-<id>.enc`。
pub fn unlock_full(root: &Path, password: &str) -> Result<Unlocked> {
    let vf = read_header(root)?;
    for (idx, slot) in vf.keyslots.iter().enumerate() {
        if slot.kind != "password" {
            continue;
        }
        if let Some(dek) = try_slot(slot, password) {
            let index_file = if idx == 0 {
                PRIMARY_INDEX.to_string()
            } else {
                format!("index-{}.enc", slot.id)
            };
            return Ok(Unlocked { dek, index_file });
        }
    }
    Err(Error::BadPassword)
}


/// 一个空间（`vault.json` 里的一个口令槽）的概要。
///
/// 空间 1 永远是主空间；之后每加一个口令，就多一个和主空间完全独立的空间。
#[derive(Clone, Debug, Serialize)]
pub struct SpaceInfo {
    /// 从 1 开始：1 = 主空间，2、3… = 额外空间
    pub ordinal: usize,
    pub id: String,
    pub label: String,
    pub primary: bool,
    /// 是否写过自己的索引文件（= 用过，可能有内容）
    pub initialized: bool,
    /// 旧库没有记录时为 0
    pub created_at: i64,
}

/// 口令槽对应的索引文件名：第一个槽恒为 `index.enc`，其余为 `index-<slot-id>.enc`。
pub fn index_file_for_slot(slot_index: usize, slot_id: &str) -> String {
    if slot_index == 0 {
        PRIMARY_INDEX.to_string()
    } else {
        format!("index-{slot_id}.enc")
    }
}

/// 从索引文件名反推 slot id；主索引（`index.enc`）返回 `None`。
pub fn slot_id_from_index_file(file: &str) -> Option<String> {
    file.strip_prefix("index-")
        .and_then(|s| s.strip_suffix(".enc"))
        .map(str::to_string)
}

/// 列出这个库里的全部空间。只读 `vault.json`，不需要口令。
pub fn spaces(root: &Path) -> Result<Vec<SpaceInfo>> {
    let vf = read_header(root)?;
    let meta = meta_dir(root)?;
    let mut out = Vec::new();
    let mut ordinal = 0usize;
    for (idx, slot) in vf.keyslots.iter().enumerate() {
        if slot.kind != "password" {
            continue;
        }
        ordinal += 1;
        let file = index_file_for_slot(idx, &slot.id);
        out.push(SpaceInfo {
            ordinal,
            id: slot.id.clone(),
            label: slot.label.clone(),
            primary: idx == 0,
            initialized: meta.join(&file).exists(),
            created_at: slot.created_at,
        });
    }
    Ok(out)
}

/// 在同一个库里再开一个独立空间，返回新空间的 slot id。
///
/// `auth` 必须能打开现有的某个口令槽（通常是当前空间的口令）；
/// 新空间封装的是**一把全新的 DEK**，用它打开是一个空库，与已有空间完全隔离。
/// 这是「隐藏空间」，不是「第二个能进同一空间的密码」。
pub fn add_space(root: &Path, auth: &str, password: &str) -> Result<String> {
    let mut vf = read_header(root)?;

    // 必须拿得出一个现有口令（当前空间的口令），才能给库加新空间
    let ok = vf
        .keyslots
        .iter()
        .any(|s| s.kind == "password" && try_slot(s, auth).is_some());
    if !ok {
        return Err(Error::BadPassword);
    }

    check_password(password)?;
    // 已经能打开本库的口令不能再加一遍，否则同一个口令出现两个入口
    if vf
        .keyslots
        .iter()
        .any(|s| s.kind == "password" && try_slot(s, password).is_some())
    {
        return Err(Error::Msg("这个口令已经能打开本库了，换一个".into()));
    }

    let dek = crypto::random_key();
    let slot = make_slot(None, "password", "额外空间", password, &dek[..])?;
    let id = slot.id.clone();
    vf.keyslots.push(slot);
    atomic_write(&root.join("vault.json"), &serde_json::to_vec_pretty(&vf)?)?;
    Ok(id)
}

/// 给已有保险库补一个第二口令（`add_space` 的旧入口，保留兼容）。
pub fn add_second(root: &Path, main_password: &str, second: &str) -> Result<()> {
    add_space(root, main_password, second).map(|_| ())
}

/// 删除一个额外空间（主空间永远不能删）。
///
/// `password` 是这个空间自己的口令：只有解开它的 slot 才能拿到它的 DEK、
/// 读出它自己的索引、把它名下的密文块一并清掉。空间还没写过索引（是空的）时不需要口令。
///
/// 顺序：先校验并算出要删哪些 blob → 从 `vault.json` 摘掉 slot（原子写，这一步起空间已消失）
/// → 删索引文件 → 删密文块。中途失败最多留下几个没人引用的密文文件，不会留下半个能打开的空间。
pub fn remove_space(root: &Path, slot_id: &str, password: Option<&str>) -> Result<RemoveSpaceReport> {
    let mut vf = read_header(root)?;
    let first_pw = vf.keyslots.iter().position(|s| s.kind == "password");
    let idx = vf
        .keyslots
        .iter()
        .position(|s| s.id == slot_id && s.kind == "password")
        .ok_or_else(|| Error::Msg("找不到这个空间".into()))?;
    if Some(idx) == first_pw {
        return Err(Error::Msg("主空间不能删除".into()));
    }

    let meta = meta_dir(root)?;
    let index_name = format!("index-{}.enc", vf.keyslots[idx].id);
    let index_path = meta.join(&index_name);
    let mut blobs: Vec<String> = Vec::new();
    let mut files = 0usize;
    if index_path.exists() {
        let pw = password.unwrap_or("");
        let dek = try_slot(&vf.keyslots[idx], pw).ok_or(Error::BadPassword)?;
        // 用这个空间自己的密钥打开它自己的索引，读出它名下的全部密文块
        let v = crate::store::Vault::open_at(root.to_path_buf(), meta.clone(), dek, &index_name)?;
        for e in v.index.entries.values() {
            for ver in &e.versions {
                if !blobs.contains(&ver.blob) {
                    blobs.push(ver.blob.clone());
                }
            }
        }
        files = v.index.entries.values().filter(|e| e.kind == "file").count();
    }

    // 先摘 slot：从这一步起这个空间就不存在了
    vf.keyslots.remove(idx);
    atomic_write(&root.join("vault.json"), &serde_json::to_vec_pretty(&vf)?)?;

    let mut freed = 0u64;
    let _ = fs::remove_file(&index_path);
    let mut removed = 0usize;
    for b in &blobs {
        let p = crate::store::blob_disk_path(root, b);
        if let Ok(md) = fs::metadata(&p) {
            freed += md.len();
        }
        if fs::remove_file(&p).is_ok() {
            removed += 1;
        }
    }
    Ok(RemoveSpaceReport { files, blobs: removed, freed_bytes: freed })
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct RemoveSpaceReport {
    pub files: usize,
    pub blobs: usize,
    pub freed_bytes: u64,
}

/// 按 slot id 改某一个空间的口令：只重新封装它自己的 DEK，文件与索引都不动。
///
/// 与 `change_password` 的区别：这里明确指定改哪个空间，不会因为输错口令改到别的空间上。
pub fn change_slot_password(root: &Path, slot_id: &str, old: &str, new: &str) -> Result<()> {
    check_password(new)?;
    let mut vf = read_header(root)?;
    let idx = vf
        .keyslots
        .iter()
        .position(|s| s.id == slot_id && s.kind == "password")
        .ok_or(Error::BadPassword)?;
    let dek = try_slot(&vf.keyslots[idx], old).ok_or(Error::BadPassword)?;
    // 复用原 slot id：非主空间的索引文件名由 id 决定，换了 id 就找不到自己的内容了。
    let id = vf.keyslots[idx].id.clone();
    let label = vf.keyslots[idx].label.clone();
    let created_at = vf.keyslots[idx].created_at;
    let mut slot = make_slot(Some(id), "password", &label, new, &dek[..])?;
    slot.created_at = created_at;
    vf.keyslots[idx] = slot;
    atomic_write(&root.join("vault.json"), &serde_json::to_vec_pretty(&vf)?)?;
    Ok(())
}

/// 改密码只需重包裹 DEK，不触碰任何文件内容。
///
/// 必须按"哪个口令能打开哪个 slot"来定位：多口令的库里，
/// 直接改第一个 password slot 会把另一个口令的入口一起顶掉。
pub fn change_password(root: &Path, old: &str, new: &str) -> Result<()> {
    check_password(new)?;
    let mut vf = read_header(root)?;
    let mut target: Option<(usize, Zeroizing<[u8; 32]>)> = None;
    for (idx, slot) in vf.keyslots.iter().enumerate() {
        if slot.kind != "password" {
            continue;
        }
        if let Some(dek) = try_slot(slot, old) {
            target = Some((idx, dek));
            break;
        }
    }
    let Some((idx, dek)) = target else {
        return Err(Error::BadPassword);
    };
    // 复用原 slot id：非主口令的索引文件名由 id 决定，换了 id 就找不到自己的内容了。
    let id = vf.keyslots[idx].id.clone();
    let label = vf.keyslots[idx].label.clone();
    let created_at = vf.keyslots[idx].created_at;
    let mut slot = make_slot(Some(id), "password", &label, new, &dek[..])?;
    slot.created_at = created_at;
    vf.keyslots[idx] = slot;
    atomic_write(&root.join("vault.json"), &serde_json::to_vec_pretty(&vf)?)?;
    Ok(())
}
