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

/// A support card row read from `master.mdb` (`support_card_data` + `text_data`).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct MasterSupportCard {
    pub id: u32,
    pub chara_id: i32,
    /// 1 = R, 2 = SR, 3 = SSR.
    pub rarity: u8,
    /// "Speed", "Stamina", "Power", "Guts", "Wit", "Pal" or "Group".
    pub kind: String,
    /// Local (JP/Global) full card name from `text_data` category 75.
    pub name: String,
    /// Card title (category 76, or the `[title]` part of `name`).
    pub title: String,
    /// Local character name (category 77 / character text data).
    pub uma: String,
    /// Character name preferring the English category (372) when the client has it.
    pub chara_name: String,
    /// ISO release date `YYYY-MM-DD` from `start_date`, or empty when absent.
    pub release: String,
}

impl MasterSupportCard {
    pub fn rarity_label(&self) -> &'static str {
        match self.rarity {
            3 => "SSR",
            2 => "SR",
            1 => "R",
            _ => "SSR",
        }
    }
}

/// Card stat type from `support_card_data.command_id` and `support_card_type`.
/// `support_card_type` 2 = Pal, 3 = Group; training cards use `command_id` 101 Speed,
/// 102 Power, 103 Guts, 105 Stamina, 106 Wit as stored in the game's master database.
fn support_card_kind(command_id: i64, support_card_type: i64) -> String {
    match support_card_type {
        2 => return "Pal".to_string(),
        3 => return "Group".to_string(),
        _ => {}
    }
    match command_id {
        101 => "Speed",
        102 => "Power",
        103 => "Guts",
        105 => "Stamina",
        106 => "Wit",
        _ => "Speed",
    }
    .to_string()
}

/// Converts a master a`start_date` epoch (JST midnight) to `YYYY-MM-DD`.
fn date_from_jst_epoch(secs: i64) -> String {
    let days = (secs + 9 * 3600).div_euclid(86_400);
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!("{y:04}-{m:02}-{d:02}")
}

/// Reads support card definitions from `master.mdb` using defensive schema inspection so both
/// Global and JP schemas load read-only without hard-coding column indexes.
pub fn load_support_cards_from_master(
    master_path: &Path,
) -> Result<Vec<MasterSupportCard>, String> {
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

    let columns: Vec<String> = conn
        .prepare("PRAGMA table_info(support_card_data)")
        .ok()
        .and_then(|mut stmt| {
            stmt.query_map([], |row| row.get::<_, String>(1))
                .ok()
                .map(|rows| rows.flatten().collect())
        })
        .unwrap_or_default();
    if !columns.iter().any(|c| c == "id") {
        return Err("support_card_data table is missing".to_string());
    }
    let pick = |name: &str, fallback: &str| -> String {
        if columns.iter().any(|c| c == name) {
            format!("`{name}`")
        } else {
            fallback.to_string()
        }
    };
    let sql = format!(
        "SELECT `id`, {}, {}, {}, {}, {} FROM support_card_data ORDER BY `id` ASC;",
        pick("chara_id", "0"),
        pick("rarity", "1"),
        pick("command_id", "0"),
        pick("support_card_type", "1"),
        pick("start_date", "0"),
    );

    let mut names = HashMap::new();
    let mut titles = HashMap::new();
    let mut umas = HashMap::new();
    let mut chara_en = HashMap::new();
    let mut chara_jp = HashMap::new();
    let text_query =
        "SELECT category, `index`, text FROM text_data WHERE category IN (6, 75, 76, 77, 372);";
    if let Ok(mut stmt) = conn.prepare(text_query) {
        if let Ok(rows) = stmt.query_map([], |row| {
            Ok((
                row.get::<_, i32>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, String>(2)?,
            ))
        }) {
            for (cat, idx, text) in rows.flatten() {
                match cat {
                    75 => {
                        names.insert(idx, text);
                    }
                    76 => {
                        titles.insert(idx, text);
                    }
                    77 => {
                        umas.insert(idx, text);
                    }
                    372 => {
                        chara_en.insert(idx, text);
                    }
                    6 => {
                        chara_jp.insert(idx, text);
                    }
                    _ => {}
                }
            }
        }
    }

    let mut stmt = conn
        .prepare(&sql)
        .map_err(|e| format!("Failed to query support_card_data: {e}"))?;
    let rows = stmt
        .query_map([], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, i64>(2)?,
                row.get::<_, i64>(3)?,
                row.get::<_, i64>(4)?,
                row.get::<_, i64>(5)?,
            ))
        })
        .map_err(|e| format!("Failed to read support_card_data: {e}"))?;

    let mut cards = Vec::new();
    for (id, chara_id, rarity, command_id, support_card_type, start_date) in rows.flatten() {
        let Ok(id) = u32::try_from(id) else {
            continue;
        };
        let name = names
            .get(&i64::from(id))
            .cloned()
            .unwrap_or_else(|| format!("Card {id}"));
        let title = titles.get(&i64::from(id)).cloned().unwrap_or_else(|| {
            name.split_once(']')
                .map(|(head, _)| format!("{head}]"))
                .unwrap_or_default()
        });
        let uma = umas.get(&i64::from(id)).cloned().unwrap_or_default();
        let chara_name = chara_en
            .get(&chara_id)
            .or_else(|| chara_jp.get(&chara_id))
            .cloned()
            .unwrap_or_else(|| uma.clone());
        cards.push(MasterSupportCard {
            id,
            chara_id: chara_id as i32,
            rarity: rarity.clamp(1, 3) as u8,
            kind: support_card_kind(command_id, support_card_type),
            name,
            title,
            uma,
            chara_name,
            release: if start_date > 0 {
                date_from_jst_epoch(start_date)
            } else {
                String::new()
            },
        });
    }
    Ok(cards)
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

/// Character profile metadata read read-only from `chara_data` plus profile text rows in
/// `text_data` when the local Global/JP database exposes them.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct MasterUmaProfile {
    pub chara_id: i32,
    pub height_cm: Option<u16>,
    pub weight: Option<String>,
    pub birthday: Option<String>,
    pub measurements: Option<String>,
    pub color_main: String,
    pub color_sub: String,
    pub catchphrase: Option<String>,
    pub bio: Option<String>,
}

/// Character compatibility scores read read-only from `succession_relation` and
/// `succession_relation_member` when both tables exist in the local database.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct MasterSuccessionRelations {
    /// Compatibility score for an unordered pair of character ids (smaller id first).
    pub pairs: HashMap<(i32, i32), i32>,
}

impl MasterSuccessionRelations {
    pub fn affinity(&self, a: i32, b: i32) -> Option<i32> {
        if a == b {
            return Some(0);
        }
        self.pairs.get(&(a.min(b), a.max(b))).copied()
    }
}

fn table_columns(conn: &rusqlite::Connection, table: &str) -> Vec<String> {
    let sql = format!("PRAGMA table_info({table})");
    conn.prepare(&sql)
        .ok()
        .and_then(|mut stmt| {
            stmt.query_map([], |row| row.get::<_, String>(1))
                .ok()
                .map(|rows| rows.flatten().collect())
        })
        .unwrap_or_default()
}

fn pick_column(columns: &[String], names: &[&str]) -> Option<String> {
    names
        .iter()
        .find(|name| columns.iter().any(|c| c.eq_ignore_ascii_case(name)))
        .map(|name| (*name).to_string())
}

fn optional_text(value: Option<rusqlite::types::Value>) -> Option<String> {
    let value = value?;
    let text = match value {
        rusqlite::types::Value::Null => return None,
        rusqlite::types::Value::Integer(v) => v.to_string(),
        rusqlite::types::Value::Real(v) => v.to_string(),
        rusqlite::types::Value::Text(v) => v,
        rusqlite::types::Value::Blob(_) => return None,
    };
    let trimmed = text.trim().to_string();
    (!trimmed.is_empty()).then_some(trimmed)
}

/// Reads character profile metadata from `master.mdb` using defensive schema introspection.
/// `chara_data` supplies height/colors/birthday/measurements; character index `text_data` rows
/// supply a short catchphrase (category 5, when present) and the longest bio-like text.
pub fn load_uma_profiles_from_master(
    master_path: &Path,
) -> Result<HashMap<i32, MasterUmaProfile>, String> {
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

    let columns = table_columns(&conn, "chara_data");
    if !columns.iter().any(|c| c == "id") {
        return Err("chara_data table is missing".to_string());
    }
    let col = |names: &[&str]| -> String {
        match pick_column(&columns, names) {
            Some(name) => format!("`{name}`"),
            None => "NULL".to_string(),
        }
    };
    let sql = format!(
        "SELECT `id`, CAST({} AS INTEGER), CAST({} AS INTEGER), CAST({} AS INTEGER), CAST({} AS TEXT), \
         CAST({} AS INTEGER), CAST({} AS INTEGER), CAST({} AS INTEGER), CAST({} AS TEXT), CAST({} AS TEXT) \
         FROM chara_data;",
        col(&["height"]),
        col(&["birth_month"]),
        col(&["birth_day"]),
        col(&["weight", "body_weight", "mass"]),
        col(&["bust"]),
        col(&["waist", "shape"]),
        col(&["hip"]),
        col(&["image_color_main"]),
        col(&["image_color_sub"]),
    );
    let mut profiles: HashMap<i32, MasterUmaProfile> = HashMap::new();
    let mut stmt = conn
        .prepare(&sql)
        .map_err(|e| format!("Failed to query chara_data: {e}"))?;
    let rows = stmt
        .query_map([], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, Option<i64>>(1)?,
                row.get::<_, Option<i64>>(2)?,
                row.get::<_, Option<i64>>(3)?,
                row.get::<_, Option<String>>(4)?,
                row.get::<_, Option<i64>>(5)?,
                row.get::<_, Option<i64>>(6)?,
                row.get::<_, Option<i64>>(7)?,
                row.get::<_, Option<String>>(8)?,
                row.get::<_, Option<String>>(9)?,
            ))
        })
        .map_err(|e| format!("Failed to read chara_data: {e}"))?;
    for row in rows.flatten() {
        let (id, height, month, day, weight, bust, waist, hip, color_main, color_sub) = row;
        let chara_id = id as i32;
        let birthday = match (month, day) {
            (Some(m), Some(d)) if (1..=12).contains(&m) && (1..=31).contains(&d) => {
                Some(format!("{m:02}/{d:02}"))
            }
            _ => None,
        };
        let measurements = match (bust, waist, hip) {
            (Some(b), Some(w), Some(h)) => Some(format!("B{b} · W{w} · H{h}")),
            (Some(b), Some(w), _) => Some(format!("B{b} · W{w}")),
            (Some(b), _, _) => Some(format!("B{b}")),
            _ => None,
        };
        profiles.insert(
            chara_id,
            MasterUmaProfile {
                chara_id,
                height_cm: height.filter(|h| *h > 0).and_then(|h| u16::try_from(h).ok()),
                weight: weight.filter(|w| !w.trim().is_empty()),
                birthday,
                measurements,
                color_main: color_main.unwrap_or_default(),
                color_sub: color_sub.unwrap_or_default(),
                ..Default::default()
            },
        );
    }

    // Character-index rows in text_data: categories 1..=32 include name/profile/catchphrase-style
    // entries; categories 370..=380 carry Global English names. Only indices that are character ids
    // are kept, and the longest non-name row becomes the bio.
    let mut texts: HashMap<i32, Vec<(i32, String)>> = HashMap::new();
    let text_query = "SELECT category, `index`, text FROM text_data \
                      WHERE (category BETWEEN 1 AND 32 OR category BETWEEN 370 AND 380) \
                      AND `index` BETWEEN 1000 AND 99999;";
    if let Ok(mut stmt) = conn.prepare(text_query) {
        if let Ok(rows) = stmt.query_map([], |row| {
            Ok((
                row.get::<_, i32>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, Option<String>>(2)?,
            ))
        }) {
            for (cat, index, text) in rows.flatten() {
                let Some(text) = text.filter(|t| !t.trim().is_empty()) else {
                    continue;
                };
                let id = index as i32;
                if profiles.contains_key(&id) {
                    texts.entry(id).or_default().push((cat, text));
                }
            }
        }
    }
    for (id, rows) in texts {
        let Some(profile) = profiles.get_mut(&id) else {
            continue;
        };
        let catchphrase_entry = [5, 4, 3].iter().find_map(|wanted| {
            rows.iter()
                .find(|(cat, text)| cat == wanted && text.chars().count() <= 160)
                .map(|(cat, text)| (*cat, text.trim().to_string()))
        });
        let catchphrase_cat = catchphrase_entry.as_ref().map(|(cat, _)| *cat);
        let bio = rows
            .iter()
            .filter(|(cat, _)| !matches!(*cat, 6 | 14 | 16 | 17 | 372))
            .filter(|(cat, _)| Some(*cat) != catchphrase_cat)
            .max_by_key(|(_, text)| text.chars().count())
            .map(|(_, text)| text.trim().to_string());
        profile.catchphrase = catchphrase_entry.map(|(_, text)| text);
        profile.bio = bio;
    }
    Ok(profiles)
}

/// Reads the default outfit dress id for one playable card (`card_data.default_dress_id`)
/// from `master.mdb` using defensive schema introspection.
pub fn load_uma_dress_id_from_master(
    master_path: &Path,
    uma_id: u32,
) -> Result<Option<u32>, String> {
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
    let columns = table_columns(&conn, "card_data");
    let Some(id_column) = pick_column(&columns, &["id", "card_id"]) else {
        return Err("card_data table is missing".to_string());
    };
    let Some(dress_column) = pick_column(&columns, &["default_dress_id", "dress_id"]) else {
        return Err("card_data has no default_dress_id column".to_string());
    };
    let sql = format!(
        "SELECT CAST(`{dress_column}` AS INTEGER) FROM card_data WHERE `{id_column}` = ?1 LIMIT 1;"
    );
    match conn.query_row(&sql, [i64::from(uma_id)], |row| row.get::<_, Option<i64>>(0)) {
        Ok(Some(dress)) if dress > 0 => Ok(u32::try_from(dress).ok()),
        Ok(_) => Ok(None),
        Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
        Err(e) => Err(format!("Failed to query card_data: {e}")),
    }
}

/// Reads character compatibility pairs from the local `succession_relation*` tables using
/// defensive schema introspection. Supports both direct pair rows and relation-group membership
/// rows; anything unrecognized is left empty so callers can fall back to aptitude scoring.
pub fn load_succession_relations_from_master(
    master_path: &Path,
) -> Result<MasterSuccessionRelations, String> {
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
    let mut relations = MasterSuccessionRelations::default();
    let mut chara_ids: std::collections::HashSet<i32> = std::collections::HashSet::new();
    if let Ok(mut stmt) = conn.prepare("SELECT id FROM chara_data;") {
        if let Ok(rows) = stmt.query_map([], |row| row.get::<_, i64>(0)) {
            chara_ids.extend(rows.flatten().map(|v| v as i32));
        }
    }
    if chara_ids.is_empty() {
        return Ok(relations);
    }

    // Group scores from succession_relation (id -> numeric points-like column).
    let mut group_scores: HashMap<i64, i32> = HashMap::new();
    let relation_columns = table_columns(&conn, "succession_relation");
    if relation_columns.iter().any(|c| c == "id") {
        let score_col = pick_column(
            &relation_columns,
            &["point", "points", "score", "value", "affinity"],
        );
        let score_expr = score_col
            .as_deref()
            .map(|c| format!("CAST(`{c}` AS INTEGER)"))
            .unwrap_or_else(|| "1".to_string());
        let sql = format!("SELECT `id`, {score_expr} FROM succession_relation;");
        if let Ok(mut stmt) = conn.prepare(&sql) {
            if let Ok(rows) = stmt.query_map([], |row| {
                Ok((row.get::<_, i64>(0)?, row.get::<_, Option<i64>>(1)?))
            }) {
                for (id, score) in rows.flatten() {
                    group_scores.insert(id, score.unwrap_or(1) as i32);
                }
            }
        }
    }

    let member_columns = table_columns(&conn, "succession_relation_member");
    if !member_columns.is_empty() {
        let mut groups: HashMap<i64, Vec<i32>> = HashMap::new();
        let sql = "SELECT * FROM succession_relation_member;";
        if let Ok(mut stmt) = conn.prepare(sql) {
            if let Ok(rows) = stmt.query_map([], |row| {
                let mut values = Vec::with_capacity(member_columns.len());
                for i in 0..member_columns.len() {
                    values.push(row.get::<_, rusqlite::types::Value>(i)?);
                }
                Ok(values)
            }) {
                for values in rows.flatten() {
                    let mut row_chars: Vec<i32> = Vec::new();
                    let mut row_group: Option<i64> = None;
                    let mut row_score: Option<i32> = None;
                    for (name, value) in member_columns.iter().zip(values.iter()) {
                        let lower = name.to_ascii_lowercase();
                        let Some(number) = (match value {
                            rusqlite::types::Value::Integer(v) => Some(*v),
                            rusqlite::types::Value::Real(v) => Some(*v as i64),
                            _ => None,
                        }) else {
                            continue;
                        };
                        let as_i32 = number as i32;
                        if chara_ids.contains(&as_i32)
                            && (lower.contains("chara") || lower.contains("member") || lower.contains("uma"))
                        {
                            if !row_chars.contains(&as_i32) {
                                row_chars.push(as_i32);
                            }
                        } else if lower == "id" || lower == "relation_id" || lower.contains("relation") {
                            if lower.contains("score") || lower.contains("point") {
                                row_score = Some(number as i32);
                            } else {
                                row_group = Some(number);
                            }
                        } else if lower.contains("point") || lower.contains("score") || lower.contains("affinity") || lower.contains("value") {
                            row_score = Some(number as i32);
                        }
                    }
                    if row_chars.len() >= 2 {
                        for pair in row_chars.windows(2) {
                            let (a, b) = (pair[0], pair[1]);
                            if a != b {
                                *relations
                                    .pairs
                                    .entry((a.min(b), a.max(b)))
                                    .or_insert(0) += row_score.unwrap_or(1);
                            }
                        }
                    } else if let (Some(group), Some(&chara)) = (row_group, row_chars.first()) {
                        let entry = groups.entry(group).or_default();
                        if !entry.contains(&chara) {
                            entry.push(chara);
                        }
                    }
                }
            }
        }
        for (group, members) in groups {
            let score = group_scores.get(&group).copied().unwrap_or(1);
            for i in 0..members.len() {
                for j in (i + 1)..members.len() {
                    let (a, b) = (members[i], members[j]);
                    if a != b {
                        *relations.pairs.entry((a.min(b), a.max(b))).or_insert(0) += score;
                    }
                }
            }
        }
    }

    // Direct pair rows stored in succession_relation itself.
    if relations.pairs.is_empty() && !relation_columns.is_empty() {
        let sql = "SELECT * FROM succession_relation;";
        if let Ok(mut stmt) = conn.prepare(sql) {
            if let Ok(rows) = stmt.query_map([], |row| {
                let mut values = Vec::with_capacity(relation_columns.len());
                for i in 0..relation_columns.len() {
                    values.push(row.get::<_, rusqlite::types::Value>(i)?);
                }
                Ok(values)
            }) {
                for values in rows.flatten() {
                    let mut row_chars: Vec<i32> = Vec::new();
                    let mut row_score: Option<i32> = None;
                    for (name, value) in relation_columns.iter().zip(values.iter()) {
                        let lower = name.to_ascii_lowercase();
                        let Some(number) = (match value {
                            rusqlite::types::Value::Integer(v) => Some(*v),
                            rusqlite::types::Value::Real(v) => Some(*v as i64),
                            _ => None,
                        }) else {
                            continue;
                        };
                        let as_i32 = number as i32;
                        if chara_ids.contains(&as_i32) && !row_chars.contains(&as_i32) {
                            row_chars.push(as_i32);
                        } else if lower.contains("point")
                            || lower.contains("score")
                            || lower.contains("affinity")
                            || lower.contains("value")
                        {
                            row_score = Some(number as i32);
                        }
                    }
                    if row_chars.len() >= 2 {
                        let (a, b) = (row_chars[0], row_chars[1]);
                        if a != b {
                            *relations
                                .pairs
                                .entry((a.min(b), a.max(b)))
                                .or_insert(0) += row_score.unwrap_or(1);
                        }
                    }
                }
            }
        }
    }
    Ok(relations)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn reads_uma_dress_id_from_card_data() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let path: PathBuf = std::env::temp_dir().join(format!(
            "umayu-master-dress-{}-{nanos}.mdb",
            std::process::id()
        ));
        {
            let conn = rusqlite::Connection::open(&path).unwrap();
            conn.execute_batch(
                "CREATE TABLE card_data (id INTEGER PRIMARY KEY, chara_id INTEGER, default_dress_id INTEGER);\
                 INSERT INTO card_data (id, chara_id, default_dress_id) VALUES (102702, 1027, 102713);",
            )
            .unwrap();
        }
        assert_eq!(
            load_uma_dress_id_from_master(&path, 102702).unwrap(),
            Some(102713)
        );
        assert_eq!(load_uma_dress_id_from_master(&path, 999999).unwrap(), None);
        let _ = std::fs::remove_file(&path);
    }
}
