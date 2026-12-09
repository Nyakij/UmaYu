//! Reads game catalog tables from `master/master.mdb`.
//!
//! Extracts live performance info, chara stage permissions, dress/costume definitions,
//! character body metadata, jukebox tracks, and localized text.

use std::collections::HashMap;
use std::path::Path;

/// Primary music title text category in `text_data` (used for both Live performances and Jukebox songs).
pub const TEXT_CATEGORY_MUSIC_NAME: i32 = 16;
/// Music credits (lyrics/composer) text category in `text_data`.
pub const TEXT_CATEGORY_MUSIC_CREDITS: i32 = 17;
/// Character name category in `text_data`.
pub const TEXT_CATEGORY_CHARA_NAME: i32 = 6;
/// Dress / costume name category in `text_data`.
pub const TEXT_CATEGORY_DRESS_NAME: i32 = 14;
/// English character name category in `text_data` (Global).
pub const TEXT_CATEGORY_CHARA_NAME_EN: i32 = 372;
/// Secondary Jukebox song title category in `text_data` (fallback for Jukebox entries).
pub const TEXT_CATEGORY_JUKEBOX_NAME: i32 = 210;

/// A live performance track definition from `live_data`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct LiveData {
    pub music_id: i32,
    pub sort: i32,
    pub music_type: i32,
    pub live_member_number: i32,
    #[serde(default = "default_dress_id")]
    pub default_main_dress: i32,
    pub condition_type: i32,
    pub has_live: i32,
    pub title: String,
    pub credits: Option<String>,
}

fn default_dress_id() -> i32 {
    101
}

/// A costume / outfit definition from `dress_data`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct DressData {
    pub id: i32,
    /// Character owner (`0` = shared/general costume usable across characters).
    pub chara_id: i32,
    pub dress_name: String,
    pub body_type: i32,
    pub body_type_sub: i32,
    pub head_sub_id: i32,
    pub general_purpose: i32,
    pub use_live: i32,
    pub use_live_theater: i32,
}

/// Character body and theme color metadata from `chara_data`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct CharaBodyInfo {
    pub chara_id: i32,
    pub height: i32,
    pub bust: i32,
    pub shape: i32,
    pub skin: i32,
    pub socks: i32,
    pub personal_dress: i32,
    pub tail_model_id: i32,
    pub color_main: String,
    pub color_sub: String,
}

/// A character permitted to stand on stage for a live track from `live_permission_data`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct LivePermissionData {
    pub music_id: i32,
    pub chara_id: i32,
}

/// A jukebox music track definition from `jukebox_music_data`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct JukeboxMusicData {
    pub music_id: i32,
    pub sort: i32,
    pub bgm_cue_name_short: Option<String>,
    pub bgm_cuesheet_name_short: Option<String>,
    pub bgm_cue_name_gamesize: Option<String>,
    pub bgm_cuesheet_name_gamesize: Option<String>,
    pub short_length: i32,
    pub is_hidden: i32,
    pub title: String,
}

/// Aggregate master data loaded from `master/master.mdb`.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct MasterData {
    pub live_songs: Vec<LiveData>,
    pub live_permissions: Vec<LivePermissionData>,
    pub jukebox_songs: Vec<JukeboxMusicData>,
    pub dresses: Vec<DressData>,
    pub dress_by_id: HashMap<i32, DressData>,
    pub dresses_by_chara: HashMap<i32, Vec<i32>>,
    pub chara_body_info: HashMap<i32, CharaBodyInfo>,
    pub chara_names: HashMap<i32, String>,
    pub live_perm_index: HashMap<i32, Vec<i32>>,
    pub has_live_data: bool,
    pub has_live_permission_data: bool,
    pub has_jukebox_data: bool,
    pub has_dress_data: bool,
    pub has_text_data: bool,
}

impl MasterData {
    /// Returns characters allowed to perform in the given live music track.
    #[allow(dead_code)]
    pub fn allowed_charas_for_live(&self, music_id: i32) -> &[i32] {
        self.live_perm_index
            .get(&music_id)
            .map(|v| v.as_slice())
            .unwrap_or(&[])
    }

    /// Looks up a character's name by `chara_id`.
    #[allow(dead_code)]
    pub fn chara_name(&self, chara_id: i32) -> Option<&str> {
        self.chara_names.get(&chara_id).map(|s| s.as_str())
    }

    /// Looks up a costume definition by `dress_id`.
    #[allow(dead_code)]
    pub fn dress_for_id(&self, dress_id: i32) -> Option<&DressData> {
        self.dress_by_id.get(&dress_id)
    }

    /// Returns a human-readable label for a dress ID.
    #[allow(dead_code)]
    pub fn dress_name(&self, dress_id: i32) -> String {
        self.dress_by_id
            .get(&dress_id)
            .map(|d| d.dress_name.clone())
            .unwrap_or_else(|| format!("Costume #{dress_id}"))
    }

    /// Returns all compatible live costumes for `chara_id`, ordered with `default_main_dress` first,
    /// followed by the character's personal outfits, and then general live costumes (`chara_id == 0`).
    #[allow(dead_code)]
    pub fn costumes_for_chara(&self, chara_id: i32, default_main_dress: i32) -> Vec<DressData> {
        let mut result = Vec::new();
        let mut seen = std::collections::HashSet::new();

        if default_main_dress > 0 {
            if let Some(d) = self.dress_by_id.get(&default_main_dress) {
                if d.chara_id == 0 || d.chara_id == chara_id {
                    seen.insert(d.id);
                    result.push(d.clone());
                }
            }
        }

        if chara_id > 0 {
            if let Some(ids) = self.dresses_by_chara.get(&chara_id) {
                for &did in ids {
                    if seen.insert(did) {
                        if let Some(d) = self.dress_by_id.get(&did) {
                            result.push(d.clone());
                        }
                    }
                }
            }
        }

        if let Some(shared_ids) = self.dresses_by_chara.get(&0) {
            for &did in shared_ids {
                if seen.insert(did) {
                    if let Some(d) = self.dress_by_id.get(&did) {
                        if d.use_live != 0 || d.use_live_theater != 0 || d.general_purpose != 0 {
                            result.push(d.clone());
                        }
                    }
                }
            }
        }

        if result.is_empty() && default_main_dress > 0 {
            result.push(DressData {
                id: default_main_dress,
                chara_id: 0,
                dress_name: format!("Stage Dress #{default_main_dress}"),
                body_type: 5,
                body_type_sub: 0,
                head_sub_id: 0,
                general_purpose: 1,
                use_live: 1,
                use_live_theater: 1,
            });
        }

        result
    }
}

/// Reads all relevant tables from `master.mdb`.
pub fn load_master_data(master_path: &Path) -> Result<MasterData, String> {
    if !master_path.is_file() {
        return Err(format!(
            "Master database not found: {}",
            master_path.display()
        ));
    }

    let conn = rusqlite::Connection::open_with_flags(
        master_path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .map_err(|e| format!("Failed to open master database: {e}"))?;

    let mut master = MasterData::default();

    // 1. Read text_data for song titles, dress names, and chara names
    let mut titles: HashMap<i32, String> = HashMap::new();
    let mut juke_fallback_titles: HashMap<i32, String> = HashMap::new();
    let mut credits: HashMap<i32, String> = HashMap::new();
    let mut chara_names: HashMap<i32, String> = HashMap::new();
    let mut dress_names: HashMap<i32, String> = HashMap::new();

    let text_query = "SELECT category, `index`, text FROM text_data WHERE category IN (6, 14, 16, 17, 210, 372);";
    if let Ok(mut stmt) = conn.prepare(text_query) {
        if let Ok(rows) = stmt.query_map([], |row| {
            let cat: i32 = row.get(0)?;
            let idx: i32 = row.get(1)?;
            let txt: String = row.get(2)?;
            Ok((cat, idx, txt))
        }) {
            for r in rows.flatten() {
                match r.0 {
                    TEXT_CATEGORY_MUSIC_NAME => {
                        titles.insert(r.1, r.2);
                    }
                    TEXT_CATEGORY_JUKEBOX_NAME => {
                        juke_fallback_titles.insert(r.1, r.2);
                    }
                    TEXT_CATEGORY_MUSIC_CREDITS => {
                        credits.insert(r.1, r.2);
                    }
                    TEXT_CATEGORY_DRESS_NAME => {
                        dress_names.insert(r.1, r.2);
                    }
                    TEXT_CATEGORY_CHARA_NAME_EN => {
                        // Prioritize English character names
                        chara_names.insert(r.1, r.2);
                    }
                    TEXT_CATEGORY_CHARA_NAME => {
                        // Fallback if not already populated by En
                        chara_names.entry(r.1).or_insert(r.2);
                    }
                    _ => {}
                }
            }
            master.has_text_data = true;
        }
    }
    master.chara_names = chara_names;

    // 2. Read live_data (with default_main_dress if available, fallback otherwise)
    let live_query_with_dress = "SELECT music_id, sort, music_type, live_member_number, default_main_dress, condition_type, has_live FROM live_data ORDER BY sort ASC, music_id ASC;";
    let mut loaded_live = false;
    if let Ok(mut stmt) = conn.prepare(live_query_with_dress) {
        if let Ok(rows) = stmt.query_map([], |row| {
            Ok((
                row.get::<_, i32>(0)?,
                row.get::<_, i32>(1)?,
                row.get::<_, i32>(2)?,
                row.get::<_, i32>(3)?,
                row.get::<_, i32>(4)?,
                row.get::<_, i32>(5)?,
                row.get::<_, i32>(6)?,
            ))
        }) {
            for r in rows.flatten() {
                let (
                    music_id,
                    sort,
                    music_type,
                    live_member_number,
                    default_main_dress,
                    condition_type,
                    has_live,
                ) = r;
                let title = titles
                    .get(&music_id)
                    .cloned()
                    .unwrap_or_else(|| format!("Live {music_id}"));
                let song_credits = credits.get(&music_id).cloned();

                master.live_songs.push(LiveData {
                    music_id,
                    sort,
                    music_type,
                    live_member_number,
                    default_main_dress,
                    condition_type,
                    has_live,
                    title,
                    credits: song_credits,
                });
            }
            master.has_live_data = true;
            loaded_live = true;
        }
    }

    if !loaded_live {
        let live_query_fallback = "SELECT music_id, sort, music_type, live_member_number, condition_type, has_live FROM live_data ORDER BY sort ASC, music_id ASC;";
        if let Ok(mut stmt) = conn.prepare(live_query_fallback) {
            if let Ok(rows) = stmt.query_map([], |row| {
                Ok((
                    row.get::<_, i32>(0)?,
                    row.get::<_, i32>(1)?,
                    row.get::<_, i32>(2)?,
                    row.get::<_, i32>(3)?,
                    row.get::<_, i32>(4)?,
                    row.get::<_, i32>(5)?,
                ))
            }) {
                for r in rows.flatten() {
                    let (music_id, sort, music_type, live_member_number, condition_type, has_live) =
                        r;
                    let title = titles
                        .get(&music_id)
                        .cloned()
                        .unwrap_or_else(|| format!("Live {music_id}"));
                    let song_credits = credits.get(&music_id).cloned();

                    master.live_songs.push(LiveData {
                        music_id,
                        sort,
                        music_type,
                        live_member_number,
                        default_main_dress: 101,
                        condition_type,
                        has_live,
                        title,
                        credits: song_credits,
                    });
                }
                master.has_live_data = true;
            }
        }
    }

    // 3. Read live_permission_data
    let perm_query = "SELECT music_id, chara_id FROM live_permission_data;";
    if let Ok(mut stmt) = conn.prepare(perm_query) {
        if let Ok(rows) = stmt.query_map([], |row| {
            Ok(LivePermissionData {
                music_id: row.get(0)?,
                chara_id: row.get(1)?,
            })
        }) {
            for r in rows.flatten() {
                master
                    .live_perm_index
                    .entry(r.music_id)
                    .or_default()
                    .push(r.chara_id);
                master.live_permissions.push(r);
            }
            master.has_live_permission_data = true;
        }
    }

    // 4. Read jukebox_music_data
    let juke_query = "SELECT music_id, sort, bgm_cue_name_short, bgm_cuesheet_name_short, bgm_cue_name_gamesize, bgm_cuesheet_name_gamesize, short_length, is_hidden FROM jukebox_music_data ORDER BY sort ASC, music_id ASC;";
    if let Ok(mut stmt) = conn.prepare(juke_query) {
        if let Ok(rows) = stmt.query_map([], |row| {
            let music_id: i32 = row.get(0)?;
            let sort: i32 = row.get(1)?;
            let bgm_cue_name_short: Option<String> = row.get(2)?;
            let bgm_cuesheet_name_short: Option<String> = row.get(3)?;
            let bgm_cue_name_gamesize: Option<String> = row.get(4)?;
            let bgm_cuesheet_name_gamesize: Option<String> = row.get(5)?;
            let short_length: i32 = row.get(6)?;
            let is_hidden: i32 = row.get(7)?;
            Ok((
                music_id,
                sort,
                bgm_cue_name_short,
                bgm_cuesheet_name_short,
                bgm_cue_name_gamesize,
                bgm_cuesheet_name_gamesize,
                short_length,
                is_hidden,
            ))
        }) {
            for r in rows.flatten() {
                let (
                    music_id,
                    sort,
                    bgm_cue_name_short,
                    bgm_cuesheet_name_short,
                    bgm_cue_name_gamesize,
                    bgm_cuesheet_name_gamesize,
                    short_length,
                    is_hidden,
                ) = r;
                let title = titles
                    .get(&music_id)
                    .or_else(|| juke_fallback_titles.get(&music_id))
                    .cloned()
                    .unwrap_or_else(|| format!("Music {music_id}"));

                master.jukebox_songs.push(JukeboxMusicData {
                    music_id,
                    sort,
                    bgm_cue_name_short,
                    bgm_cuesheet_name_short,
                    bgm_cue_name_gamesize,
                    bgm_cuesheet_name_gamesize,
                    short_length,
                    is_hidden,
                    title,
                });
            }
            master.has_jukebox_data = true;
        }
    }

    // 5. Read dress_data for Winning Live costume customization
    let dress_query = "SELECT id, chara_id, body_type, body_type_sub, head_sub_id, general_purpose, use_live, use_live_theater FROM dress_data ORDER BY disp_order ASC, id ASC;";
    if let Ok(mut stmt) = conn.prepare(dress_query) {
        if let Ok(rows) = stmt.query_map([], |row| {
            Ok((
                row.get::<_, i32>(0)?,
                row.get::<_, i32>(1)?,
                row.get::<_, i32>(2)?,
                row.get::<_, i32>(3)?,
                row.get::<_, i32>(4)?,
                row.get::<_, i32>(5)?,
                row.get::<_, i32>(6)?,
                row.get::<_, i32>(7)?,
            ))
        }) {
            for r in rows.flatten() {
                let (
                    id,
                    chara_id,
                    body_type,
                    body_type_sub,
                    head_sub_id,
                    general_purpose,
                    use_live,
                    use_live_theater,
                ) = r;
                let dress_name = dress_names
                    .get(&id)
                    .cloned()
                    .unwrap_or_else(|| format!("Costume #{id}"));
                let dress = DressData {
                    id,
                    chara_id,
                    dress_name,
                    body_type,
                    body_type_sub,
                    head_sub_id,
                    general_purpose,
                    use_live,
                    use_live_theater,
                };
                master
                    .dresses_by_chara
                    .entry(chara_id)
                    .or_default()
                    .push(id);
                master.dress_by_id.insert(id, dress.clone());
                master.dresses.push(dress);
            }
            master.has_dress_data = true;
        }
    }

    // 6. Read chara_data for character body type and UI theme colors
    let chara_query = "SELECT id, height, bust, shape, skin, socks, personal_dress, tail_model_id, image_color_main, image_color_sub FROM chara_data;";
    if let Ok(mut stmt) = conn.prepare(chara_query) {
        if let Ok(rows) = stmt.query_map([], |row| {
            Ok(CharaBodyInfo {
                chara_id: row.get(0)?,
                height: row.get(1)?,
                bust: row.get(2)?,
                shape: row.get(3)?,
                skin: row.get(4)?,
                socks: row.get(5)?,
                personal_dress: row.get(6)?,
                tail_model_id: row.get(7)?,
                color_main: row.get::<_, Option<String>>(8)?.unwrap_or_default(),
                color_sub: row.get::<_, Option<String>>(9)?.unwrap_or_default(),
            })
        }) {
            for r in rows.flatten() {
                master.chara_body_info.insert(r.chara_id, r);
            }
        }
    }

    Ok(master)
}
