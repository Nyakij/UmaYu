//! Winning Live costume catalog: per-character dress list and head variants
//! enriched with 3D asset availability from the installed game manifest.
//!
//! Asset naming conventions (verified against the local game manifest):
//! - Personal body prefab: `3d/chara/body/bdy{chara_id:04}_{sub:02}/pfb_bdy{chara_id:04}_{sub:02}`
//! - Generic body prefab:  `3d/chara/body/bdy{body_type:04}_{sub:02}/pfb_bdy{body_type:04}_{sub:02}`
//! - Head variant prefab:  `3d/chara/head/chr{chara_id:04}_{sub:02}/pfb_chr{chara_id:04}_{sub:02}`
//! - Dress icon bundle:    `outgame/dress/dress_{dress_id:06}_0_{colorset:02}` (colorset `00` first)

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread;

use crate::gameaudio::ManifestEntry;
use crate::gameaudio::master::{DressData, MasterData};

/// A dress option paired with the on-disk availability of its 3D assets.
#[derive(Debug, Clone)]
pub struct CostumeOption {
    pub dress: DressData,
    /// True when a body prefab for this dress exists on disk (personal or generic by `body_type`).
    pub body_ready: bool,
    /// True when the head prefab variant paired with this dress exists on disk.
    pub head_ready: bool,
}

/// A head / hairstyle variant of a character (`3d/chara/head/chr{id}_{sub}`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeadVariant {
    /// Head sub ID (`dress_data.head_sub_id` domain, e.g. `0`, `2`, `30`, `90`).
    pub sub_id: i32,
    /// True when the head prefab bundle exists on disk.
    pub on_disk: bool,
}

/// Complete costume information for one character: wearable dresses + head variants.
#[derive(Debug, Clone)]
pub struct CharaCostumeInfo {
    pub chara_id: i32,
    /// Live-compatible costumes; the song default (when valid) is always kept first.
    pub costumes: Vec<CostumeOption>,
    /// Head variants discovered in the manifest for this character, ascending by `sub_id`.
    pub heads: Vec<HeadVariant>,
}

/// Returns the manifest name prefix of all body prefabs for a dress's body key.
///
/// Personal dresses (`dress.chara_id > 0`) resolve to the owning character's dedicated body
/// (`bdy{chara_id}`); general dresses resolve to the generic body of their `body_type`.
pub fn body_dir_prefix(dress: &DressData, chara_id: i32) -> String {
    let key = if dress.chara_id > 0 {
        dress.chara_id
    } else {
        chara_id.max(0)
    };
    format!("3d/chara/body/bdy{key:04}")
}

/// Returns the manifest name prefix of a character's head variant directory.
pub fn head_dir_prefix(chara_id: i32, head_sub_id: i32) -> String {
    format!("3d/chara/head/chr{chara_id:04}_{head_sub_id:02}")
}

/// True when at least one body prefab under the dress's body directory is downloaded on disk.
fn body_prefab_on_disk(
    dress: &DressData,
    chara_id: i32,
    manifest: &[ManifestEntry],
    game_dir: &Path,
) -> bool {
    let prefix = body_dir_prefix(dress, chara_id);
    manifest
        .iter()
        .filter(|e| e.name.starts_with(&prefix) && e.name.contains("/pfb_bdy"))
        .any(|e| e.exists_on_disk(game_dir))
}

/// True when any body prefab for the dress is listed in the manifest at all
/// (regardless of download state) — used to drop unknown body types.
fn body_prefab_in_manifest(dress: &DressData, chara_id: i32, manifest: &[ManifestEntry]) -> bool {
    let prefix = body_dir_prefix(dress, chara_id);
    manifest
        .iter()
        .any(|e| e.name.starts_with(&prefix) && e.name.contains("/pfb_bdy"))
}

/// True when the head prefab for `chara_id` + `head_sub_id` is downloaded on disk.
fn head_prefab_on_disk(
    chara_id: i32,
    head_sub_id: i32,
    manifest: &[ManifestEntry],
    game_dir: &Path,
) -> bool {
    let prefix = head_dir_prefix(chara_id, head_sub_id);
    manifest
        .iter()
        .filter(|e| e.name.starts_with(&prefix) && e.name.contains("/pfb_chr"))
        .any(|e| e.exists_on_disk(game_dir))
}

/// Enumerates downloaded head variants (`pfb_chr{id}_{sub}` prefabs) for a character from the manifest.
fn scan_head_variants(
    chara_id: i32,
    manifest: &[ManifestEntry],
    game_dir: &Path,
) -> Vec<HeadVariant> {
    let prefix = format!("3d/chara/head/chr{chara_id:04}_");
    let pfb_tag = format!("pfb_chr{chara_id:04}_");
    let mut found: Vec<HeadVariant> = Vec::new();
    for e in manifest {
        if !e.name.starts_with(&prefix) {
            continue;
        }
        let Some((_, file)) = e.name.rsplit_once('/') else {
            continue;
        };
        if !file.starts_with(&pfb_tag) {
            continue;
        }
        let sub_str = &file[pfb_tag.len()..];
        if sub_str.is_empty() || !sub_str.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let Ok(sub_id) = sub_str.parse::<i32>() else {
            continue;
        };
        if !e.exists_on_disk(game_dir) {
            continue;
        }
        if !found.iter().any(|h| h.sub_id == sub_id) {
            found.push(HeadVariant {
                sub_id,
                on_disk: true,
            });
        }
    }
    found.sort_by_key(|h| h.sub_id);
    found
}

/// Builds the complete costume info for a character from `dress_data` + manifest availability.
///
/// Starts from `MasterData::costumes_for_chara` (song default first, then personal and general
/// live costumes), drops entries whose body prefab family is entirely absent from the manifest
/// (unknown `body_type`) unless they are the song default, and flags remaining entries with
/// body/head download readiness.
pub fn build_chara_costume_info(
    chara_id: i32,
    default_main_dress: i32,
    master: &MasterData,
    manifest: &[ManifestEntry],
    game_dir: &Path,
) -> CharaCostumeInfo {
    let mut heads = scan_head_variants(chara_id, manifest, game_dir);

    let mut costumes = Vec::new();
    for dress in master.costumes_for_chara(chara_id, default_main_dress) {
        let is_default = dress.id == default_main_dress;
        if !is_default
            && dress.chara_id != chara_id
            && !body_prefab_in_manifest(&dress, chara_id, manifest)
        {
            continue;
        }

        let body_ready = body_prefab_on_disk(&dress, chara_id, manifest, game_dir);
        let head_ready = head_prefab_on_disk(chara_id, dress.head_sub_id, manifest, game_dir);
        if !head_ready && !heads.iter().any(|h| h.sub_id == dress.head_sub_id) {
            // Keep dress-referenced heads selectable even when their bundle is not downloaded.
            heads.push(HeadVariant {
                sub_id: dress.head_sub_id,
                on_disk: false,
            });
            heads.sort_by_key(|h| h.sub_id);
        }

        costumes.push(CostumeOption {
            dress,
            body_ready,
            head_ready,
        });
    }

    CharaCostumeInfo {
        chara_id,
        costumes,
        heads,
    }
}

/// Background build request for one character's costume info.
struct CostumeReq {
    key: (i32, i32),
    game_dir: String,
    master: MasterData,
    manifest: Arc<Vec<ManifestEntry>>,
}

/// Background build response for one character's costume info.
struct CostumeResp {
    key: (i32, i32),
    game_dir: String,
    info: CharaCostumeInfo,
}

/// Lazily built per-character costume catalog cache for the Live tab pickers.
///
/// Entries are keyed by `(chara_id, song default dress)` and built on a background worker
/// thread (one manifest scan per character); the whole cache is discarded when the active
/// game directory changes (region switch or rescan).
pub struct CostumeCatalog {
    game_dir: String,
    cache: HashMap<(i32, i32), Arc<CharaCostumeInfo>>,
    in_flight: HashSet<(i32, i32)>,
    tx_req: Sender<CostumeReq>,
    rx_resp: Receiver<CostumeResp>,
}

impl Default for CostumeCatalog {
    fn default() -> Self {
        let (tx_req, rx_req) = channel::<CostumeReq>();
        let (tx_resp, rx_resp) = channel::<CostumeResp>();

        thread::spawn(move || {
            while let Ok(req) = rx_req.recv() {
                let info = build_chara_costume_info(
                    req.key.0,
                    req.key.1,
                    &req.master,
                    &req.manifest,
                    Path::new(&req.game_dir),
                );
                let _ = tx_resp.send(CostumeResp {
                    key: req.key,
                    game_dir: req.game_dir,
                    info,
                });
            }
        });

        Self {
            game_dir: String::new(),
            cache: HashMap::new(),
            in_flight: HashSet::new(),
            tx_req,
            rx_resp,
        }
    }
}

impl CostumeCatalog {
    /// Returns the cached costume info for a character, or queues a background build.
    ///
    /// Returns `None` while the build is in flight (callers fall back to the raw
    /// `MasterData::costumes_for_chara` list and repaint until it arrives).
    pub fn get_or_request(
        &mut self,
        chara_id: i32,
        default_main_dress: i32,
        master: &MasterData,
        manifest: &Arc<Vec<ManifestEntry>>,
        game_dir: &str,
    ) -> Option<Arc<CharaCostumeInfo>> {
        if chara_id <= 0 {
            return None;
        }
        if self.game_dir != game_dir {
            self.game_dir = game_dir.to_string();
            self.cache.clear();
            self.in_flight.clear();
        }

        let key = (chara_id, default_main_dress);
        if let Some(info) = self.cache.get(&key) {
            return Some(Arc::clone(info));
        }
        if self.in_flight.contains(&key) {
            return None;
        }

        self.in_flight.insert(key);
        let _ = self.tx_req.send(CostumeReq {
            key,
            game_dir: game_dir.to_string(),
            master: master.clone(),
            manifest: Arc::clone(manifest),
        });
        None
    }

    /// Polls finished background builds into the cache once per frame.
    /// Returns `true` when at least one new costume info became available.
    pub fn poll(&mut self) -> bool {
        let mut updated = false;
        while let Ok(resp) = self.rx_resp.try_recv() {
            self.in_flight.remove(&resp.key);
            if resp.game_dir == self.game_dir {
                self.cache.insert(resp.key, Arc::new(resp.info));
                updated = true;
            }
        }
        updated
    }
}
