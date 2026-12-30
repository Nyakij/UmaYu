//! The app's display language: English (the default) or Vietnamese, picked in Settings →
//! Appearance and saved as `lang` in settings.json (`UMALORD_LANG` overrides it).
//!
//! Every label is written in English in the code, and that English text is the key of the
//! Vietnamese table below: `t!("Mode")` gives "Chế độ" in Vietnamese and "Mode" in English. Text
//! with no entry yet stays English, so the UI never breaks on a missing translation. Text with
//! values goes through `tf!("Saved {}.", path)`: the template is translated whole, then `{}` (in
//! order) or `{0}`, `{1}` (by position, for translations that reorder) are filled in.
//!
//! What stays English in the Vietnamese UI, on purpose:
//! - Game data: names of umas, outfits, support cards, skills, races, courses and events.
//! - Game terms: Speed, Stamina, Power, Guts, Wit; Turf, Dirt; Sprint, Mile, Medium, Long; the
//!   running styles (Front, Pace, Late, End, Front Runner…); Champions Meeting (CM), Team Trials,
//!   League of Heroes (LoH); scenario names (URA Finale, Unity Cup, Grand Concert, Trackblazer…);
//!   Career, trainee, uma, support card, deck, limit break (LB, MLB), potential, aptitude, spark,
//!   parent, hint, SP, skill point, meta, tier, build, preset, roster, profile, server.
//! - Text meant for the AI (agent tool schemas and results, the Ask tab's system prompt), the
//!   digest, the CLI and logs.
//!
//! The app's own words, kept the same everywhere: Home = Trang chủ, Collection = Bộ sưu tập,
//! Career = Career, Ask = Hỏi đáp, Plan = Kế hoạch, Race sim = Mô phỏng đua, Results = Kết quả,
//! Notes = Ghi chú, Settings = Cài đặt, Help = Trợ giúp, Reload = Tải lại; the planner's buttons
//! ✨ Recommend whole deck = ✨ Gợi ý cả deck, 💾 Save plan = 💾 Lưu kế hoạch, ▶ Simulate =
//! ▶ Mô phỏng; Skills to buy = Skill cần mua.

use std::collections::HashMap;
use std::fmt::{Display, Write};
use std::sync::OnceLock;
#[cfg(not(test))]
use std::sync::atomic::{AtomicU8, Ordering};

/// A display language.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
pub enum Lang {
    #[default]
    En,
    Vi,
}

impl Lang {
    pub const ALL: [Lang; 2] = [Lang::En, Lang::Vi];

    /// The name saved in settings.json and taken by `UMALORD_LANG`.
    pub fn key(self) -> &'static str {
        match self {
            Lang::En => "en",
            Lang::Vi => "vi",
        }
    }

    pub fn from_key(key: &str) -> Option<Lang> {
        Lang::ALL
            .into_iter()
            .find(|l| l.key() == key.trim().to_ascii_lowercase())
    }

    /// The language's own name, as the picker shows it in every language.
    pub fn label(self) -> &'static str {
        match self {
            Lang::En => "English",
            Lang::Vi => "Tiếng Việt",
        }
    }
}

#[cfg(not(test))]
static CURRENT: AtomicU8 = AtomicU8::new(0);

#[cfg(test)]
thread_local! {
    /// Per-thread display language so parallel unit tests calling `lang::set()` never race.
    static TEST_CURRENT: std::cell::Cell<u8> = const { std::cell::Cell::new(0) };
}

/// The language the UI is drawn in, app-wide (read by code that has no `App`).
pub fn current() -> Lang {
    #[cfg(not(test))]
    let idx = CURRENT.load(Ordering::Relaxed);
    #[cfg(test)]
    let idx = TEST_CURRENT.with(std::cell::Cell::get);
    Lang::ALL[usize::from(idx).min(Lang::ALL.len() - 1)]
}

/// Switch the language; the next frame is drawn in it.
pub fn set(lang: Lang) {
    let idx = Lang::ALL.iter().position(|l| *l == lang).unwrap_or(0) as u8;
    #[cfg(not(test))]
    CURRENT.store(idx, Ordering::Relaxed);
    #[cfg(test)]
    TEST_CURRENT.with(|slot| slot.set(idx));
}

/// The Vietnamese table, built once from `VI`.
fn vi() -> &'static HashMap<&'static str, &'static str> {
    static MAP: OnceLock<HashMap<&'static str, &'static str>> = OnceLock::new();
    MAP.get_or_init(|| VI.iter().copied().collect())
}

/// `text` in the current language; the English itself when there's no translation.
pub fn tr(text: &str) -> &str {
    tr_in(current(), text)
}

/// `text` in an explicit display language without reading global state.
pub fn tr_in<'a>(lang: Lang, text: &'a str) -> &'a str {
    match lang {
        Lang::En => text,
        Lang::Vi => vi().get(text).copied().unwrap_or(text),
    }
}

/// Fill a template localized in an explicit display language.
pub fn fill_in(lang: Lang, template: &str, args: &[&dyn Display]) -> String {
    fill(tr_in(lang, template), args)
}

/// The Vietnamese text for `text`, when the table has an entry (independent of the current
/// language). The shortcut reference's coverage test reads it without touching global state.
#[cfg(test)]
pub fn vi_text(text: &str) -> Option<&'static str> {
    vi().get(text).copied()
}

/// Fill a translated template: `{}` takes the next value, `{0}`, `{1}` a value by position.
pub fn fill(template: &str, args: &[&dyn Display]) -> String {
    let mut out = String::with_capacity(template.len() + 16);
    let mut next = 0;
    let mut rest = template;
    while let Some(i) = rest.find('{') {
        out.push_str(&rest[..i]);
        let tail = &rest[i + 1..];
        match tail.find('}') {
            Some(j) if tail[..j].bytes().all(|b| b.is_ascii_digit()) => {
                let index = if j == 0 {
                    next += 1;
                    next - 1
                } else {
                    tail[..j].parse().unwrap_or(usize::MAX)
                };
                if let Some(arg) = args.get(index) {
                    let _ = write!(out, "{arg}");
                }
                rest = &tail[j + 1..];
            }
            _ => {
                out.push('{');
                rest = tail;
            }
        }
    }
    out.push_str(rest);
    out
}

/// `t!("English text")`: the text in the current language.
macro_rules! t {
    ($text:expr) => {
        $crate::lang::tr($text)
    };
}

/// `tf!("Saved {}.", path)`: a translated template filled with values, as a `String`.
macro_rules! tf {
    ($text:expr $(, $arg:expr)* $(,)?) => {
        $crate::lang::fill($crate::lang::tr($text), &[$(&$arg as &dyn std::fmt::Display),*])
    };
}

/// English → Vietnamese. One entry per distinct English text; the same text shares one entry.
const VI: &[(&str, &str)] = &[
    // Settings: the sections.
    ("⚙ Settings", "⚙ Cài đặt"),
    ("Profile", "Hồ sơ"),
    (
        "Whose account this is, and saving, loading or emptying it.",
        "Tài khoản này của ai, và lưu, tải hoặc làm trống nó.",
    ),
    ("Appearance", "Giao diện"),
    (
        "Language, dark or light, the colour theme, Seiun Sky, and the size of everything.",
        "Ngôn ngữ, chế độ tối hoặc sáng, chủ đề màu, Seiun Sky và kích thước của mọi thứ.",
    ),
    ("Data and updates", "Dữ liệu và cập nhật"),
    (
        "Where the game data comes from, how old it is, and how to refresh it.",
        "Dữ liệu game lấy từ đâu, cũ đến mức nào và cách làm mới.",
    ),
    ("Game audio", "Âm thanh game"),
    (
        "Connect to local game files to play live music, jukebox tracks and cuesheets.",
        "Kết nối với file game cục bộ để phát nhạc live, jukebox và cuesheet.",
    ),
    ("AI assistant", "Trợ lý AI"),
    (
        "Who answers on the Ask tab: free models through OpenCode, local models through Ollama, Claude or Google Gemini with your key.",
        "Ai trả lời ở tab Hỏi đáp: model miễn phí qua OpenCode, model cục bộ qua Ollama, hoặc Claude / Google Gemini bằng key của bạn.",
    ),
    ("About", "Giới thiệu"),
    (
        "Version, credits, license and keyboard shortcuts.",
        "Phiên bản, ghi công, giấy phép và phím tắt.",
    ),
    (
        "Changes save as you make them.",
        "Thay đổi được lưu ngay khi bạn thực hiện.",
    ),
    ("Close (Esc)", "Đóng (Esc)"),
    // Settings → Profile.
    (
        "Renamed the account to {}.",
        "Đã đổi tên tài khoản thành {}.",
    ),
    ("Couldn't save the name: {}", "Không lưu được tên: {}"),
    ("Trainer name", "Tên trainer"),
    (
        "Whose account this is. It's saved in account/umas.md and in profiles you save.",
        "Tài khoản này của ai. Tên được lưu trong account/umas.md và trong các profile bạn lưu.",
    ),
    ("e.g. Sam", "vd. Sam"),
    (
        "Saved when you press Enter or click elsewhere. Home greets you by it.",
        "Lưu khi bạn nhấn Enter hoặc bấm ra chỗ khác. Trang chủ sẽ chào bạn bằng tên này.",
    ),
    (
        "Uma Musume runs separate servers with different content. The game data in this app is for Global.",
        "Uma Musume có nhiều server riêng với nội dung khác nhau. Dữ liệu game trong app này dành cho bản Global.",
    ),
    (
        "The game data, meta sheet and simulator are all for Global.",
        "Dữ liệu game, meta sheet và trình mô phỏng đều dành cho bản Global.",
    ),
    ("Your collection", "Bộ sưu tập của bạn"),
    ("{} umas · {} support cards{}", "{} uma · {} support card{}"),
    (" · last updated {}", " · cập nhật lần cuối {}"),
    ("Data folder", "Thư mục dữ liệu"),
    (
        "Everything the app saves lives here: your account, plans, results and profiles.",
        "Mọi thứ app lưu đều nằm ở đây: tài khoản, kế hoạch, kết quả và profile của bạn.",
    ),
    ("📂 Open folder", "📂 Mở thư mục"),
    (
        "The UmaYu folder wasn't found.",
        "Không tìm thấy thư mục UmaYu.",
    ),
    ("Your data", "Dữ liệu của bạn"),
    ("📤 Save my data", "📤 Lưu dữ liệu của tôi"),
    (
        "Your umas, cards, parents, plans and results in one .umalord.json file, to keep or share.",
        "Uma, card, parent, kế hoạch và kết quả của bạn trong một file .umalord.json để giữ lại hoặc chia sẻ.",
    ),
    ("Saved {}.", "Đã lưu {}."),
    ("Show", "Hiện"),
    ("📥 Load a profile", "📥 Tải một profile"),
    (
        "Switch to a saved account. What's here is backed up first.",
        "Chuyển sang một tài khoản đã lưu. Dữ liệu hiện tại sẽ được sao lưu trước.",
    ),
    ("📝 Set up my collection", "📝 Thiết lập bộ sưu tập"),
    (
        "Click the umas and cards you own, and set stars and limit breaks.",
        "Bấm chọn các uma và card bạn sở hữu, rồi đặt số sao và limit break.",
    ),
    ("Danger zone", "Vùng nguy hiểm"),
    ("⚠ Start over…", "⚠ Làm lại từ đầu…"),
    ("Start over", "Làm lại từ đầu"),
    (
        "Back this account up to profiles/backups, then empty the app for a new one. You'll be asked to confirm.",
        "Sao lưu tài khoản này vào profiles/backups, rồi làm trống app cho tài khoản mới. Bạn sẽ được hỏi xác nhận.",
    ),
    // Settings → Appearance.
    ("Language", "Ngôn ngữ"),
    (
        "The language of the app's labels and messages.",
        "Ngôn ngữ của nhãn và thông báo trong app.",
    ),
    ("Mode", "Chế độ"),
    ("◐ System", "◐ Theo hệ thống"),
    ("☀ Light", "☀ Sáng"),
    ("🌙 Dark", "🌙 Tối"),
    (
        "Follow Windows: dark when Windows is dark",
        "Theo Windows: tối khi Windows để chế độ tối",
    ),
    ("Theme", "Chủ đề"),
    (
        "The accent colour of buttons and highlights, and the background. Click one to try it.",
        "Màu nhấn của nút và phần làm nổi bật, cùng hình nền. Bấm vào một chủ đề để thử.",
    ),
    ("Sunset", "Hoàng hôn"),
    ("Starry night", "Đêm sao"),
    ("Track day", "Ngày đua"),
    ("Ink", "Mực"),
    (
        "Sky blue, with soft clouds",
        "Xanh da trời, với những đám mây mềm",
    ),
    (
        "Cherry-blossom pink, with falling petals",
        "Hồng hoa anh đào, với cánh hoa rơi",
    ),
    (
        "Warm orange, with an evening sun",
        "Cam ấm, với mặt trời chiều",
    ),
    ("Violet, with stars and a moon", "Tím, với sao và trăng"),
    (
        "Trophy gold, with the rails of a racetrack",
        "Vàng cúp, với rào chắn trường đua",
    ),
    (
        "High contrast black and white, plain background",
        "Đen trắng tương phản cao, nền trơn",
    ),
    ("Background", "Hình nền"),
    (
        "Sky and decorations behind the pages",
        "Bầu trời và trang trí phía sau các trang",
    ),
    (
        "The theme's gradient, clouds, petals, stars or rails. Ink has none.",
        "Dải màu, mây, cánh hoa, sao hoặc rào chắn của chủ đề. Chủ đề Mực không có.",
    ),
    (
        "Chibi Seiun Sky, the app's mascot. She's only drawn where nothing else is, so she never covers your data.",
        "Chibi Seiun Sky, linh vật của app. Cô ấy chỉ được vẽ ở chỗ trống nên không bao giờ che dữ liệu của bạn.",
    ),
    ("Everywhere", "Mọi nơi"),
    (
        "On Home, on empty pages, and small beside every page title",
        "Ở Trang chủ, các trang trống, và nhỏ cạnh tiêu đề mỗi trang",
    ),
    ("Home and empty pages", "Trang chủ và trang trống"),
    (
        "Beside Home's welcome, and on pages with nothing to show yet",
        "Cạnh lời chào ở Trang chủ, và trên các trang chưa có gì để hiển thị",
    ),
    ("Off", "Tắt"),
    ("Nowhere", "Không hiện ở đâu"),
    ("Size", "Kích thước"),
    (
        "Makes everything bigger or smaller, text and all. Ctrl+plus and Ctrl+minus do the same for this session.",
        "Phóng to hoặc thu nhỏ mọi thứ, kể cả chữ. Ctrl+cộng và Ctrl+trừ làm tương tự cho phiên này.",
    ),
    ("Reset to 100%", "Đặt lại 100%"),
    ("Density", "Mật độ"),
    (
        "How much space there is between things.",
        "Khoảng cách giữa các thành phần.",
    ),
    ("Comfortable", "Thoải mái"),
    ("Roomier, easier to read", "Rộng rãi, dễ đọc hơn"),
    ("Compact", "Gọn"),
    (
        "Tighter spacing, more on screen",
        "Khoảng cách hẹp, hiện được nhiều hơn",
    ),
    // Settings → Appearance → Navigation.
    ("Navigation", "Điều hướng"),
    (
        "Choose which tabs appear in the top bar. Home is always shown.",
        "Chọn các tab hiển thị trên thanh menu trên cùng. Trang chủ luôn luôn hiển thị.",
    ),
    ("📚 Collection", "📚 Bộ sưu tập"),
    ("🏇 Career", "🏇 Career"),
    ("💬 Ask", "💬 Hỏi đáp"),
    ("🎵 Music", "🎵 Âm nhạc"),
    (
        "Show or hide the Collection tab",
        "Ẩn hoặc hiện tab Bộ sưu tập",
    ),
    ("Show or hide the Career tab", "Ẩn hoặc hiện tab Career"),
    ("Show or hide the Ask tab", "Ẩn hoặc hiện tab Hỏi đáp"),
    (
        "Show or hide the Music tab (when Game audio is enabled)",
        "Ẩn hoặc hiện tab Âm nhạc (khi tính năng Âm thanh game được bật)",
    ),
    (
        "Home is always shown as a safe default. Hidden tabs can still be accessed via shortcuts.",
        "Trang chủ luôn luôn hiển thị làm mặc định an toàn. Các tab bị ẩn vẫn có thể truy cập qua phím tắt.",
    ),
    ("📌 Pinned favorite tab", "📌 Tab yêu thích đã ghim"),
    (
        "Pinned favorite (Right-click to unpin)",
        "Tab yêu thích đã ghim (Bấm chuột phải để bỏ ghim)",
    ),
    ("Right-click to pin", "Bấm chuột phải để ghim"),
    ("Unpin tab", "Bỏ ghim tab"),
    ("📌 Pin as favorite", "📌 Ghim làm tab yêu thích"),
    ("Open pinned tab on startup", "Mở tab đã ghim khi khởi động"),
    (
        "Start UmaYu on your pinned favorite tab instead of Home",
        "Khởi động UmaYu tại tab yêu thích đã ghim thay vì Home",
    ),
    ("Pinned tab: {0} {1}", "Tab đã ghim: {0} {1}"),
    (
        "Pinned tab: {0} {1} (Currently hidden — Home will open on startup)",
        "Tab đã ghim: {0} {1} (Đang bị ẩn — Home sẽ mở khi khởi động)",
    ),
    (
        "No pinned tab. Right-click any tab in the top bar to pin it.",
        "Chưa ghim tab nào. Bấm chuột phải vào bất kỳ tab nào trên thanh menu để ghim.",
    ),
    ("Unpin", "Bỏ ghim"),
    // Settings → Data and updates.
    ("unknown", "không rõ"),
    ("Champions Meeting schedule", "Lịch Champions Meeting"),
    (
        "Official dates, race conditions and the skills that won't activate come from the game's news on umamusume.com. Umalator (umalator.app) gives the exact course and estimates the events not announced yet.",
        "Ngày chính thức, điều kiện đua và các skill sẽ không kích hoạt lấy từ tin tức của game trên umamusume.com. Umalator (umalator.app) cung cấp chính xác đường đua và ước tính các sự kiện chưa được công bố.",
    ),
    ("Event banners cache", "Bộ nhớ đệm banner sự kiện"),
    (
        "The official announcement artwork Home's \"Coming up\" cards show, kept as compressed WebP in %APPDATA%\\UmaYu\\cache\\event_banners so it loads instantly next time.",
        "Ảnh banner thông báo chính thức mà thẻ \"Sắp diễn ra\" ở Home hiển thị, được lưu dạng WebP nén trong %APPDATA%\\UmaYu\\cache\\event_banners để lần sau tải ngay lập tức.",
    ),
    ("{} images · {}", "{} ảnh · {}"),
    ("Empty", "Trống"),
    ("🗑 Clear banner cache", "🗑 Xóa bộ nhớ đệm banner"),
    (
        "Delete every cached banner image",
        "Xóa toàn bộ ảnh banner đã lưu trong bộ nhớ đệm",
    ),
    ("📂 Open folder", "📂 Mở thư mục"),
    (
        "Open the banner cache folder in Windows Explorer",
        "Mở thư mục bộ nhớ đệm banner trong Windows Explorer",
    ),
    (
        "Cleared {} cached banner images ({}).",
        "Đã xóa {} ảnh banner trong bộ nhớ đệm ({}).",
    ),
    (
        "no %APPDATA% folder to clear",
        "không tìm thấy thư mục %APPDATA% để xóa",
    ),
    ("no %APPDATA% folder", "không tìm thấy thư mục %APPDATA%"),
    ("Legend Race", "Legend Race"),
    (
        "Fetch the latest schedule when the app starts (at most every 6 hours)",
        "Tải lịch mới nhất khi app khởi động (tối đa 6 giờ một lần)",
    ),
    ("not fetched yet", "chưa tải"),
    ("· fetched {}", "· đã tải {}"),
    ("Checking…", "Đang kiểm tra…"),
    ("🔄 Refresh now", "🔄 Làm mới ngay"),
    (
        "Fetch the news and Umalator's presets again",
        "Tải lại tin tức và preset của Umalator",
    ),
    ("Last checked {}.", "Kiểm tra lần cuối {}."),
    ("Game data", "Dữ liệu game"),
    (
        "Every uma, support card, skill, race and event on the Global server.",
        "Mọi uma, support card, skill, race và event trên server Global.",
    ),
    (
        "Built {} · {} umas · {} support cards · {} skills · {} races",
        "Tạo ngày {} · {} uma · {} support card · {} skill · {} race",
    ),
    (
        "The race simulator's skills and courses, and its Champions Meeting presets (Moomoolator, umalator.app).",
        "Skill và đường đua của trình mô phỏng đua, cùng preset Champions Meeting của nó (Moomoolator, umalator.app).",
    ),
    (
        "Built {} · {} courses · {} event presets",
        "Tạo ngày {} · {} đường đua · {} preset sự kiện",
    ),
    (
        "Read {} · community opinion, not game data",
        "Đọc ngày {} · ý kiến cộng đồng, không phải dữ liệu game",
    ),
    (
        "Not downloaded (knowledge/data/pvp_meta.json is missing).",
        "Chưa tải (thiếu knowledge/data/pvp_meta.json).",
    ),
    ("Skill tier list", "Bảng tier skill"),
    (
        "The community skills spreadsheet's Team Trials and Champions Meeting tiers, shown on skills and used by the Rating auto-pick.",
        "Tier Team Trials và Champions Meeting từ bảng tính skill của cộng đồng, hiển thị trên skill và dùng cho auto-pick theo Rating.",
    ),
    (
        "Sheet updated {} · {} skills · community opinion, not game data",
        "Sheet cập nhật {} · {} skill · ý kiến cộng đồng, không phải dữ liệu game",
    ),
    (
        "Not downloaded (knowledge/data/skill_tiers.json is missing).",
        "Chưa tải (thiếu knowledge/data/skill_tiers.json).",
    ),
    ("Refreshing it", "Làm mới dữ liệu"),
    (
        "Install Python 3, then run one of these in PowerShell from the UmaYu folder, and press 🔄 Reload (F5). The meta sheet changes most often.",
        "Cài Python 3, rồi chạy một trong các lệnh này trong PowerShell từ thư mục UmaYu, sau đó nhấn 🔄 Tải lại (F5). Meta sheet thay đổi thường xuyên nhất.",
    ),
    ("📋 Copy", "📋 Sao chép"),
    (
        "Copy the command, to paste in PowerShell in the UmaYu folder",
        "Sao chép lệnh để dán vào PowerShell trong thư mục UmaYu",
    ),
    ("Advanced", "Nâng cao"),
    (
        "📝 Browse notes and data files",
        "📝 Xem ghi chú và file dữ liệu",
    ),
    (
        "Read the markdown files in this folder: insights, plans, results, your roster files and the knowledge notes",
        "Đọc các file markdown trong thư mục này: insights, kế hoạch, kết quả, file roster của bạn và các ghi chú kiến thức",
    ),
    ("📂 Open the game data folder", "📂 Mở thư mục dữ liệu game"),
    // Settings → Game audio.
    (
        "Connect to local Uma Musume game installation files to enable Audio Player, Jukebox, and Live Music.",
        "Kết nối với file cài đặt Uma Musume trên máy để sử dụng Trình phát nhạc, Jukebox và Live Music.",
    ),
    ("Enable", "Bật tính năng"),
    (
        "Enable Game Audio features using local game assets.",
        "Bật tính năng Âm thanh game bằng tài nguyên game cục bộ.",
    ),
    ("Enable Game Audio plug-in", "Bật plug-in Âm thanh game"),
    (
        "Game audio is currently disabled. Enable it above to configure and load game tracks.",
        "Âm thanh game hiện đang tắt. Bật ở phía trên để cấu hình và tải các bài nhạc.",
    ),
    ("Output device", "Thiết bị phát âm thanh"),
    (
        "Choose default audio playback output device for Music.",
        "Chọn thiết bị phát âm thanh đầu ra mặc định cho Nhạc.",
    ),
    ("System default (auto)", "Mặc định hệ thống (tự động)"),
    ("System default", "Mặc định hệ thống"),
    ("Active: {}", "Đang dùng: {}"),
    ("🔄 Rescan", "🔄 Quét lại"),
    (
        "Rescan active audio output devices (e.g. newly plugged headphones)",
        "Quét lại các thiết bị âm thanh đang hoạt động (ví dụ: vừa cắm tai nghe)",
    ),
    (
        "Music plays through the selected device instead of the Windows default. Headphones must be connected and active to appear in the list.",
        "Nhạc phát qua thiết bị được chọn, không theo thiết bị mặc định của Windows. Tai nghe phải đang được cắm/kết nối để xuất hiện trong danh sách.",
    ),
    ("Default volume", "Âm lượng mặc định"),
    (
        "Default music playback volume applied on startup.",
        "Âm lượng nhạc mặc định áp dụng khi khởi động.",
    ),
    ("Default vocal volume", "Âm lượng vocal mặc định"),
    (
        "Default vocal volume for Music Live performers applied on startup.",
        "Âm lượng vocal mặc định cho các ca sĩ trong Music Live khi khởi động.",
    ),
    (
        "⚠ Volumes above 200% may cause excessive loudness and risk hearing damage.",
        "⚠ Mức âm lượng trên 200% có thể gây âm lượng nguy hiểm và tổn hại thính giác.",
    ),
    ("High volume warning", "Cảnh báo âm lượng lớn"),
    (
        "Setting volume above 200% may cause excessive loudness, audio clipping, and risk hearing damage. Do you want to continue?",
        "Thiết lập âm lượng trên 200% có thể gây âm lượng quá mức, méo tiếng và nguy cơ tổn hại thính giác. Bạn có muốn tiếp tục?",
    ),
    ("Continue", "Tiếp tục"),
    (
        "Audio output switched to {}",
        "Đã chuyển thiết bị phát sang {}",
    ),
    ("Device not found: {}", "Không tìm thấy thiết bị: {}"),
    (
        "Default audio device not available",
        "Không có thiết bị âm thanh mặc định",
    ),
    ("Game directory", "Thư mục game"),
    (
        "Path to the Persistent directory containing dat, meta, and master folders.",
        "Đường dẫn tới thư mục Persistent chứa các thư mục dat, meta và master.",
    ),
    ("e.g. C:\\...\\Persistent", "vd. C:\\...\\Persistent"),
    ("🔍 Auto-detect", "🔍 Dò tự động"),
    (
        "Scan for Global, Steam JP, and DMM JP installations",
        "Quét tìm các bản cài đặt Global, Steam JP và DMM JP",
    ),
    (
        "Reload manifest and master databases from disk",
        "Tải lại manifest và database master từ đĩa",
    ),
    ("Detected games", "Bản cài phát hiện được"),
    (
        "Found game installations on this computer.",
        "Các bản cài đặt game tìm thấy trên máy tính này.",
    ),
    ("Valid", "Hợp lệ"),
    ("Incomplete", "Chưa đủ file"),
    (
        "Current status of the game data reader.",
        "Trạng thái hiện tại của trình đọc dữ liệu game.",
    ),
    ("Disabled", "Đã tắt"),
    ("No game directory selected.", "Chưa chọn thư mục game."),
    ("Idle. Ready to load.", "Sẵn sàng tải."),
    ("Scanning for installations…", "Đang quét tìm bản cài đặt…"),
    (
        "Loading manifest and master databases…",
        "Đang nạp manifest và database master…",
    ),
    ("Loaded successfully.", "Đã tải thành công."),
    (
        "Manifest: {} audio entries · Master: {} live songs, {} jukebox tracks",
        "Manifest: {} mục audio · Master: {} bài live, {} bài jukebox",
    ),
    ("Advanced: Key", "Nâng cao: Khóa giải mã"),
    (
        "Custom hex encryption key for meta database (optional).",
        "Khóa giải mã hex tùy chỉnh cho database meta (tùy chọn).",
    ),
    (
        "Leave blank to use standard game keys",
        "Để trống để dùng khóa mặc định của game",
    ),
    // Settings → AI assistant.
    ("Answered by", "Người trả lời"),
    (
        "Who answers your questions on the Ask tab.",
        "Ai trả lời câu hỏi của bạn ở tab Hỏi đáp.",
    ),
    ("🆓 OpenCode · free models", "🆓 OpenCode · model miễn phí"),
    (
        "Free models through OpenCode. No account or key; weaker than Claude.",
        "Model miễn phí qua OpenCode. Không cần tài khoản hay key; yếu hơn Claude.",
    ),
    ("🔑 Claude API · your key", "🔑 Claude API · key của bạn"),
    (
        "Claude with your own Anthropic API key; use is billed to that key.",
        "Claude với API key Anthropic của riêng bạn; chi phí tính vào key đó.",
    ),
    (
        "✨ Google Gemini API · your key",
        "✨ Google Gemini API · key của bạn",
    ),
    (
        "Google Gemini with your own API key; use is billed to that key.",
        "Google Gemini với API key của riêng bạn; chi phí tính vào key đó.",
    ),
    (
        "A question is being answered; switch when it's done.",
        "Đang trả lời một câu hỏi; hãy đổi khi xong.",
    ),
    // Settings → AI assistant: Ollama (local models).
    ("🦙 Ollama · local models", "🦙 Ollama · model cục bộ"),
    (
        "A model on your own PC through Ollama: nothing is sent online. Needs Ollama installed.",
        "Model chạy trên máy bạn qua Ollama: không gửi gì lên mạng. Cần cài Ollama.",
    ),
    ("🦙 Ollama · local model", "🦙 Ollama · model cục bộ"),
    ("No Ollama model selected yet", "Chưa chọn model Ollama"),
    (
        "Pick a local model in Settings → AI assistant, then Test & Refresh models.",
        "Chọn model cục bộ ở Cài đặt → Trợ lý AI, rồi bấm Kiểm tra & làm mới model.",
    ),
    (
        "No Ollama model selected yet: open Settings → AI assistant, then Test & Refresh models.",
        "Chưa chọn model Ollama: mở Cài đặt → Trợ lý AI, rồi bấm Kiểm tra & làm mới model.",
    ),
    (
        "A model on your own PC (via Ollama)",
        "Model chạy trên máy bạn (qua Ollama)",
    ),
    (
        "🔒 Local: the model runs on this PC and nothing is sent online.",
        "🔒 Cục bộ: model chạy trên máy này và không gửi gì lên mạng.",
    ),
    ("Server", "Máy chủ"),
    (
        "Ollama runs the model on this PC. UmaYu still uses OpenCode as its bridge, so your questions and the game data never go online.",
        "Ollama chạy model trên máy này. UmaYu vẫn dùng OpenCode làm cầu nối, nên câu hỏi và dữ liệu game không bao giờ lên mạng.",
    ),
    ("🔌 Test & Refresh models", "🔌 Kiểm tra & làm mới model"),
    (
        "Lists the models installed on this server.",
        "Liệt kê các model đã cài trên máy chủ này.",
    ),
    ("↺ Reset", "↺ Đặt lại"),
    (
        "Back to http://localhost:11434",
        "Quay lại http://localhost:11434",
    ),
    ("Contacting Ollama…", "Đang liên hệ Ollama…"),
    (
        "Is Ollama installed and its server running? The guide below has the steps.",
        "Ollama đã cài và máy chủ đang chạy chưa? Hướng dẫn bên dưới có các bước.",
    ),
    (
        "No models installed yet: pull one in a terminal (ollama pull qwen3:8b), then Test again.",
        "Chưa có model nào: tải một model trong terminal (ollama pull qwen3:8b), rồi kiểm tra lại.",
    ),
    (
        "Test the server to list the models installed on it.",
        "Bấm kiểm tra máy chủ để liệt kê các model đã cài.",
    ),
    (
        "Checking what this model can do…",
        "Đang xem model này làm được gì…",
    ),
    (
        "🔧 Tool calling: it can run UmaYu's tools",
        "🔧 Gọi được tool: model chạy được tool của UmaYu",
    ),
    (
        "⚠ No tool calling: it can answer, but not with UmaYu's tools",
        "⚠ Không gọi được tool: model vẫn trả lời, nhưng không dùng được tool của UmaYu",
    ),
    (
        "A model without tool calling can't look up your roster or run the simulator.",
        "Model không gọi được tool thì không tra được roster hay chạy mô phỏng.",
    ),
    ("Context window", "Cửa sổ ngữ cảnh"),
    (
        "Auto: whatever the model was built with. A bigger window needs more memory.",
        "Auto: theo đúng cửa sổ model được huấn luyện. Cửa sổ lớn hơn cần nhiều bộ nhớ hơn.",
    ),
    (
        "A bigger window holds more of your plans and data, and needs more memory.",
        "Cửa sổ lớn hơn chứa được nhiều kế hoạch và dữ liệu hơn, và cần nhiều bộ nhớ hơn.",
    ),
    (
        "📖 Guide: Connect Ollama to UmaYu",
        "📖 Hướng dẫn: Kết nối Ollama với UmaYu",
    ),
    // Settings → AI assistant: the in-app Ollama guide.
    (
        "Ollama is a free, open-source app that runs AI models on your own PC. Once its server is running, UmaYu can use those models offline.",
        "Ollama là app mã nguồn mở, miễn phí, chạy AI model ngay trên máy bạn. Khi máy chủ của nó chạy, UmaYu dùng được các model đó offline.",
    ),
    ("1. Install Ollama", "1. Cài Ollama"),
    (
        "Download the Windows installer from",
        "Tải bộ cài Windows từ",
    ),
    ("2. Pull a model", "2. Tải một model"),
    (
        "The Windows app starts the server itself; ollama serve starts it by hand. To give the models a bigger window, set this before starting it:",
        "App Windows tự khởi động máy chủ; ollama serve để tự bật. Muốn model có cửa sổ lớn hơn, đặt lệnh này trước khi khởi động:",
    ),
    ("3. Point UmaYu at it", "3. Trỏ UmaYu vào đó"),
    (
        "Keep the server URL above, click Test & Refresh models, pick a model, then ask on the Ask tab.",
        "Giữ nguyên địa chỉ máy chủ ở trên, bấm Kiểm tra & làm mới model, chọn một model, rồi hỏi ở tab Hỏi đáp.",
    ),
    (
        "Models by graphics-card memory",
        "Model theo VRAM của card đồ họa",
    ),
    (
        "The model must support tool calling. Smaller models are weaker than Claude and get fine numbers wrong.",
        "Model phải gọi được tool. Model nhỏ yếu hơn Claude và hay sai ở các con số chi tiết.",
    ),
    ("If something goes wrong", "Nếu có trục trặc"),
    (
        "Cannot reach Ollama: start it (ollama serve) and check the URL above.",
        "Không kết nối được Ollama: bật nó (ollama serve) và kiểm tra địa chỉ ở trên.",
    ),
    (
        "No models listed: pull one with ollama pull, then Test again.",
        "Không thấy model nào: tải bằng ollama pull, rồi kiểm tra lại.",
    ),
    (
        "Answers without your data: pick a larger model that supports tool calling.",
        "Trả lời mà không dùng dữ liệu của bạn: chọn model lớn hơn có gọi được tool.",
    ),
    (
        "Very slow: use a smaller model or a smaller context window.",
        "Rất chậm: dùng model nhỏ hơn hoặc cửa sổ ngữ cảnh nhỏ hơn.",
    ),
    (
        "A database error after an OpenCode upgrade: click Reset OpenCode session DB above. UmaYu keeps its own session database, so the OpenCode you use elsewhere is unaffected.",
        "Lỗi database sau khi nâng cấp OpenCode: bấm Đặt lại OpenCode session DB ở trên. UmaYu giữ database session riêng, nên OpenCode bạn dùng ở nơi khác không bị ảnh hưởng.",
    ),
    // Settings → AI assistant: maintaining UmaYu's own OpenCode session database.
    ("Maintenance", "Bảo trì"),
    (
        "🧹 Reset OpenCode session DB",
        "🧹 Đặt lại OpenCode session DB",
    ),
    (
        "UmaYu keeps its own OpenCode session database, separate from any OpenCode you use elsewhere. Resetting it clears this chat's history on OpenCode's side and fixes a database error after an OpenCode upgrade.",
        "UmaYu giữ database session OpenCode riêng, tách khỏi mọi OpenCode bạn dùng ở nơi khác. Đặt lại sẽ xoá lịch sử cuộc trò chuyện này phía OpenCode và khắc phục lỗi database sau khi nâng cấp OpenCode.",
    ),
    ("A question is being answered.", "Đang trả lời một câu hỏi."),
    (
        "Only UmaYu's own database is cleared; an OpenCode installed elsewhere on this PC keeps its own.",
        "Chỉ database của UmaYu bị xoá; OpenCode cài ở nơi khác trên máy này vẫn giữ database của nó.",
    ),
    (
        "UmaYu's OpenCode data folder isn't available.",
        "Không tìm được thư mục dữ liệu OpenCode của UmaYu.",
    ),
    (
        "OpenCode session database reset. The next question starts a fresh conversation.",
        "Đã đặt lại database session OpenCode. Câu hỏi tiếp theo sẽ bắt đầu cuộc trò chuyện mới.",
    ),
    (
        "Resetting OpenCode's session database…",
        "Đang đặt lại database session OpenCode…",
    ),
    (
        "OpenCode session database is already empty; nothing to reset.",
        "Database session OpenCode đang trống; không có gì để đặt lại.",
    ),
    (
        "UmaYu's OpenCode session database was reset. The question ran again on a fresh database.",
        "Database session OpenCode của UmaYu đã được đặt lại. Câu hỏi đã chạy lại trên database mới.",
    ),
    (
        "couldn't move {} aside: {}",
        "không chuyển được {} sang chỗ khác: {}",
    ),
    ("couldn't delete {}: {}", "không xoá được {}: {}"),
    // Settings → About.
    (
        "Your Uma Musume: Pretty Derby (Global) companion. Plan careers on the community meta, race them in a real simulator, and keep your whole collection at hand.",
        "Người bạn đồng hành Uma Musume: Pretty Derby (Global) của bạn. Lên kế hoạch career theo meta cộng đồng, cho chạy đua trong trình mô phỏng thật, và luôn có cả bộ sưu tập trong tầm tay.",
    ),
    ("Releases and downloads", "Bản phát hành và tải về"),
    (
        "Report a bug or suggest an idea",
        "Báo lỗi hoặc góp ý tưởng",
    ),
    ("Credits", "Ghi công"),
    ("Original project", "Dự án gốc"),
    (
        "UmaYu is a fork of brickc4's umaLord, the companion app this project builds on",
        "UmaYu là bản fork của umaLord (brickc4), ứng dụng đồng hành mà dự án này kế thừa",
    ),
    ("Race simulator", "Trình mô phỏng đua"),
    (
        "third-party crates cridecoder (CRIWARE ACB/AWB/HCA decoding), cpal (WASAPI audio output), rusqlite (SQLite manifest reading), lz4_flex (UnityFS LZ4 decompression)",
        "các crate bên thứ ba cridecoder (giải mã CRIWARE ACB/AWB/HCA), cpal (xuất âm thanh WASAPI), rusqlite (đọc manifest SQLite), lz4_flex (giải nén UnityFS LZ4)",
    ),
    ("Game audio reference", "Nguồn tham khảo Game audio"),
    (
        "UmamusumeExplorer by MarshmallowAndroid: inspiration and reference for the game audio concept",
        "UmamusumeExplorer của MarshmallowAndroid: nguồn cảm hứng và tham khảo ý tưởng tính năng âm thanh game",
    ),
    ("Meta picks", "Lựa chọn meta"),
    ("Skill tiers", "Tier skill"),
    ("Glossary and tips", "Thuật ngữ và mẹo"),
    ("Chibi art", "Hình chibi"),
    (
        "uma.guide: umas, cards, skills, races and events",
        "uma.guide: uma, card, skill, race và event",
    ),
    (
        "a port of Moomoolator (TheCing/uma-tools), which builds on alpha123's Umalator and kachi-dev's VFalator",
        "bản port của Moomoolator (TheCing/uma-tools), dựa trên Umalator của alpha123 và VFalator của kachi-dev",
    ),
    (
        "the community \"PvP Deck & Uma Recommendation\" sheet by Lightning, Daptrius and Henry",
        "sheet cộng đồng \"PvP Deck & Uma Recommendation\" của Lightning, Daptrius và Henry",
    ),
    (
        "the community \"Uma Musume Skills Spreadsheet\" tier list by Dylan, formatted by sayaduck",
        "bảng tier \"Uma Musume Skills Spreadsheet\" của cộng đồng do Dylan lập, sayaduck trình bày",
    ),
    (
        "GameTora, uma.guide and other community guides, each cited in knowledge/mechanics.md",
        "GameTora, uma.guide và các hướng dẫn cộng đồng khác, mỗi nguồn đều được trích dẫn trong knowledge/mechanics.md",
    ),
    ("License", "Giấy phép"),
    (
        "GPL-3.0-or-later: the race simulator ports Moomoolator, which is GPL-3.0-or-later. The source is on GitHub and in the app folder.",
        "GPL-3.0-or-later: trình mô phỏng đua là bản port của Moomoolator, vốn theo GPL-3.0-or-later. Mã nguồn có trên GitHub và trong thư mục app.",
    ),
    (
        "Uma Musume: Pretty Derby is © Cygames, Inc. UmaYu is an unofficial fan project, not affiliated with or endorsed by Cygames.",
        "Uma Musume: Pretty Derby là © Cygames, Inc. UmaYu là dự án fan không chính thức, không liên kết hay được Cygames bảo trợ.",
    ),
    ("Keyboard shortcuts", "Phím tắt"),
    // Keyboard shortcuts.
    (
        "Switch tabs: Home, Collection, Career, Ask",
        "Chuyển tab: Trang chủ, Bộ sưu tập, Career, Hỏi đáp",
    ),
    ("Open Settings", "Mở Cài đặt"),
    (
        "Jump to the page's search box",
        "Nhảy tới ô tìm kiếm của trang",
    ),
    (
        "Save the plan (on Career → Plan)",
        "Lưu kế hoạch (ở Career → Kế hoạch)",
    ),
    (
        "Reload your roster, game data and plans from disk",
        "Tải lại roster, dữ liệu game và kế hoạch từ ổ đĩa",
    ),
    (
        "Close Help, a dialog, or the details panel",
        "Đóng Trợ giúp, hộp thoại hoặc bảng chi tiết",
    ),
    ("Open this Help", "Mở Trợ giúp này"),
    // The tabs.
    ("Home", "Trang chủ"),
    (
        "Your stable at a glance, the next Champions Meeting, and shortcuts to common jobs.",
        "Tổng quan đội uma của bạn, Champions Meeting kế tiếp và lối tắt cho các việc thường làm.",
    ),
    ("Collection", "Bộ sưu tập"),
    (
        "Everything you own: umas and support cards, plus every skill in the game and where you can get it.",
        "Mọi thứ bạn sở hữu: uma và support card, cùng mọi skill trong game và nơi có thể lấy được.",
    ),
    (
        "Plan a career, race the build against others in the simulator, and log what really happened.",
        "Lên kế hoạch career, cho build đua với các build khác trong trình mô phỏng, và ghi lại kết quả thực tế.",
    ),
    ("Ask", "Hỏi đáp"),
    (
        "Ask questions about your account in plain English and get answers from your own data.",
        "Đặt câu hỏi về tài khoản bằng ngôn ngữ tự nhiên và nhận câu trả lời từ chính dữ liệu của bạn.",
    ),
    ("Notes", "Ghi chú"),
    (
        "Read the notes, plans and insights saved in this folder.",
        "Đọc ghi chú, kế hoạch và insights đã lưu trong thư mục này.",
    ),
    ("Plan", "Kế hoạch"),
    (
        "Plan a career step by step: goal, trainee, deck of support cards, and skills to buy.",
        "Lên kế hoạch career từng bước: mục tiêu, trainee, deck support card và skill cần mua.",
    ),
    ("Race sim", "Mô phỏng đua"),
    (
        "Race two builds against each other many times to see which one wins, and by how much.",
        "Cho hai build đua với nhau nhiều lần để xem bên nào thắng và thắng bao nhiêu.",
    ),
    ("Results", "Kết quả"),
    (
        "Write down what really happened in careers and events, so plans can be checked against it.",
        "Ghi lại những gì thực sự xảy ra trong career và sự kiện, để đối chiếu với kế hoạch.",
    ),
    // Top bar, toasts and status bar.
    (
        "Settings (Ctrl+,): your profile, language, look and theme, game data, the AI assistant",
        "Cài đặt (Ctrl+,): hồ sơ, ngôn ngữ, giao diện và chủ đề, dữ liệu game, trợ lý AI",
    ),
    (
        "Help (?): what each tab does, how to plan a career, and the game's words",
        "Trợ giúp (?): công dụng từng tab, cách lên kế hoạch career và thuật ngữ game",
    ),
    (
        "Reload (F5): re-read your roster, game data and plans from disk",
        "Tải lại (F5): đọc lại roster, dữ liệu game và kế hoạch từ ổ đĩa",
    ),
    (
        "Reloaded your roster, game data and plans.",
        "Đã tải lại roster, dữ liệu game và kế hoạch.",
    ),
    ("Couldn't open {}: {}", "Không mở được {}: {}"),
    (
        "Ctrl+S saves the plan on Career → Plan.",
        "Ctrl+S lưu kế hoạch ở Career → Kế hoạch.",
    ),
    (
        "Whose account this is. ⚙ Settings → Profile renames it or switches accounts.",
        "Tài khoản này của ai. ⚙ Cài đặt → Hồ sơ để đổi tên hoặc chuyển tài khoản.",
    ),
    ("📁 Data folder", "📁 Thư mục dữ liệu"),
    ("📁 Your data folder", "📁 Thư mục dữ liệu của bạn"),
    (
        "⚠ Using a built-in snapshot: the UmaYu folder wasn't found",
        "⚠ Đang dùng bản dữ liệu dựng sẵn: không tìm thấy thư mục UmaYu",
    ),
    ("Roster last updated {}", "Roster cập nhật lần cuối {}"),
    (
        "Your roster files were last updated {}.",
        "File roster của bạn được cập nhật lần cuối {}.",
    ),
    (
        "⚠ Game data missing: run tools/update_knowledge.py",
        "⚠ Thiếu dữ liệu game: hãy chạy tools/update_knowledge.py",
    ),
    (
        "Game data from uma.guide, {}",
        "Dữ liệu game từ uma.guide, {}",
    ),
    ("Game data from uma.guide", "Dữ liệu game từ uma.guide"),
    (
        "Game data from uma.guide{}. Global server: {} umas · {} support cards · {} skills",
        "Dữ liệu game từ uma.guide{}. Server Global: {} uma · {} support card · {} skill",
    ),
    ("⚠ {} unread lines", "⚠ {} dòng không đọc được"),
    (
        "⚠ {} lines in your roster files couldn't be read",
        "⚠ {} dòng trong file roster không đọc được",
    ),
    (
        "{} lines in your roster files couldn't be read:\n{}",
        "{} dòng trong file roster không đọc được:\n{}",
    ),
    // Help.
    ("❓ Help", "❓ Trợ giúp"),
    ("What each tab is for", "Công dụng của từng tab"),
    (
        "Overview of UmaYu's main features and navigation.",
        "Tổng quan về các chức năng chính và cách điều hướng trong UmaYu.",
    ),
    ("Go there", "Đi tới đó"),
    ("All", "Tất cả"),
    ("Pages & tabs", "Trang & tab"),
    ("Career workflow", "Quy trình career"),
    ("Shortcuts", "Phím tắt"),
    ("Glossary", "Từ điển thuật ngữ"),
    ("Music", "Âm nhạc"),
    ("(Beta)", "(Beta)"),
    ("Music (Beta)", "Âm nhạc (Beta)"),
    (
        "Game audio library: browse sound files, jukebox songs, and live music.",
        "Thư viện âm thanh game: duyệt file âm thanh, bài hát jukebox và sân khấu live.",
    ),
    ("Umas", "Uma"),
    (
        "Owned umas, outfits, star ranks and awakened potential levels.",
        "Các uma sở hữu, outfit, hạng sao và cấp potential thức tỉnh.",
    ),
    ("Support cards", "Support card"),
    (
        "Owned support cards, limit break levels and training effects.",
        "Các support card sở hữu, cấp limit break và hiệu ứng huấn luyện.",
    ),
    ("Skills", "Skill"),
    (
        "Complete skill catalog, SP costs, and acquisition sources.",
        "Toàn bộ danh mục skill trong game, giá SP và nguồn sở hữu.",
    ),
    ("Files", "File"),
    (
        "Browse and inspect local CRIWARE audio archives (ACB/AWB), play wave cues, and export WAV.",
        "Duyệt và kiểm tra file âm thanh CRIWARE cục bộ (ACB/AWB), phát wave cue và xuất WAV.",
    ),
    ("Jukebox", "Jukebox"),
    (
        "In-game jukebox catalog with short preview and full game-size playback.",
        "Danh mục jukebox trong game với bản nghe thử ngắn và bản game-size hoàn chỉnh.",
    ),
    ("Live", "Live"),
    (
        "Multi-track live stage player with synchronized lyrics and performer lineup controls.",
        "Trình phát sân khấu live đa track kèm lời bài hát đồng bộ và điều khiển đội hình biểu diễn.",
    ),
    ("📝 Notes and files", "📝 Ghi chú và file"),
    (
        "Read the markdown files in this folder: insights, plans, results and your roster files. It's in ⚙ Settings → Data and updates.",
        "Đọc các file markdown trong thư mục này: insights, kế hoạch, kết quả và file roster của bạn. Nằm ở ⚙ Cài đặt → Dữ liệu và cập nhật.",
    ),
    (
        "Planning a career, start to finish",
        "Lên kế hoạch career từ đầu đến cuối",
    ),
    (
        "Recommended step-by-step workflow from goal setting to result logging.",
        "Quy trình từng bước đề xuất từ khi chọn mục tiêu đến lúc ghi nhận kết quả.",
    ),
    (
        "Open 🏇 Career → 📋 Plan and pick a goal. For a Champions Meeting, click the upcoming one and the course fills in, and the 📈 Meta card shows what the community's PvP sheet recommends for it.",
        "Mở 🏇 Career → 📋 Kế hoạch và chọn mục tiêu. Với Champions Meeting, bấm vào kỳ sắp tới để tự điền đường đua, và thẻ 📈 Meta sẽ hiện những gì sheet PvP của cộng đồng đề xuất.",
    ),
    (
        "Pick a trainee. The ✨ suggestions are the sheet's picks you own (★), then your umas with the best aptitudes for that course.",
        "Chọn trainee. Các gợi ý ✨ là lựa chọn của sheet mà bạn sở hữu (★), sau đó là các uma có aptitude tốt nhất cho đường đua đó.",
    ),
    (
        "Press ✨ Recommend whole deck, or click each slot to choose cards yourself. The sheet's cards come first (★); hover a card to see why it was picked.",
        "Nhấn ✨ Gợi ý cả deck, hoặc bấm từng ô để tự chọn card. Card của sheet được ưu tiên (★); rê chuột lên card để xem lý do được chọn.",
    ),
    (
        "Under Skills to buy, press ✨ Auto-pick. It buys the sheet's skills first, then the ones that gain the most on the course, within your skill points.",
        "Ở mục Skill cần mua, nhấn ✨ Auto-pick. Nó mua skill của sheet trước, rồi đến các skill có lợi nhất trên đường đua, trong giới hạn skill point của bạn.",
    ),
    (
        "Press 💾 Save plan. ▶ Simulate races the plan on the 🏁 Race sim page.",
        "Nhấn 💾 Lưu kế hoạch. ▶ Mô phỏng sẽ cho kế hoạch chạy đua ở trang 🏁 Mô phỏng đua.",
    ),
    (
        "After the career, log what happened on the 🏆 Results page.",
        "Sau career, ghi lại kết quả ở trang 🏆 Kết quả.",
    ),
    (
        "Quick actions and navigation keys available anywhere in the app.",
        "Các phím thao tác nhanh và điều hướng dùng được ở mọi nơi trong app.",
    ),
    (
        "Switch tabs: Home, Collection, Career, Ask, Music",
        "Chuyển tab: Trang chủ, Bộ sưu tập, Career, Hỏi đáp, Âm nhạc",
    ),
    (
        "Switch to Music tab (when Game Audio is enabled)",
        "Chuyển sang tab Âm nhạc (khi bật Âm thanh game)",
    ),
    ("Words you'll see", "Thuật ngữ bạn sẽ gặp"),
    (
        "General game terms, in short, from knowledge/mechanics.md. Hover a term to see where it comes from.",
        "Thuật ngữ game chung (giữ nguyên tiếng Anh), tóm tắt từ knowledge/mechanics.md. Rê chuột lên thuật ngữ để xem nguồn.",
    ),
    ("Search terms…", "Tìm thuật ngữ…"),
    (
        "No terms match your search.",
        "Không tìm thấy thuật ngữ phù hợp.",
    ),
    ("Clear search", "Xóa tìm kiếm"),
    ("General knowledge of the game", "Kiến thức chung về game"),
    ("Source: {}", "Nguồn: {}"),
    // Help: Dynamic glossary entries from mechanics.md (faithful to source).
    (
        "A horse girl. You train one in each career; that uma is the trainee.",
        "Một cô gái ngựa. Mỗi career bạn huấn luyện một uma; uma đó là trainee.",
    ),
    (
        "A version of an uma, like [Reeling in the Big One]. Each outfit has its own unique skill and aptitudes, and is trained separately.",
        "Một phiên bản của uma, như [Reeling in the Big One]. Mỗi outfit có unique skill và aptitude riêng, và được huấn luyện độc lập.",
    ),
    (
        "An uma's star rank, 1 to 5. Raising it makes her stronger, including her unique skill. Only 3★ umas pass their unique on as a green spark.",
        "Hạng sao của uma, từ 1 đến 5. Nâng sao giúp uma mạnh hơn, kể cả unique skill. Chỉ uma 3★ trở lên mới truyền unique skill dưới dạng green spark.",
    ),
    (
        "Unlocks an uma's own skills in steps. At P5 all of them are available to buy.",
        "Mở khóa dần các skill riêng của uma theo từng mốc. Ở P5 tất cả đều có thể mua được.",
    ),
    (
        "A letter grade, S down to G, for a surface, a distance and a running style. A or better is what you want; lower grades slow her down, and the style grade also scales her Wit.",
        "Điểm chữ từ S xuống G cho cự ly, mặt sân và running style. Nên đạt từ A trở lên; hạng thấp hơn làm uma chạy chậm đi, và hạng style còn làm giảm chỉ số Wit hiệu dụng.",
    ),
    (
        "Front Runner leads from the start. Pace Chaser runs just behind the leaders. Late Surger waits mid-pack and moves up late. End Closer stays at the back and sprints at the end.",
        "Front Runner dẫn đầu từ lúc xuất phát. Pace Chaser chạy ngay sau nhóm dẫn đầu. Late Surger chờ ở giữa đoàn rồi vươn lên muộn. End Closer ở cuối đoàn và bứt tốc ở đoạn cuối.",
    ),
    (
        "Speed, Stamina, Power, Guts and Wit. Past 1200 a stat counts half in races.",
        "Speed, Stamina, Power, Guts và Wit. Trong cuộc đua, chỉ số vượt quá 1200 chỉ tính một nửa giá trị.",
    ),
    (
        "A trainee's bonus to training gains in some stats, like Wit +20%.",
        "Thưởng thêm của trainee cho lượng tăng khi huấn luyện một số chỉ số, như Wit +20%.",
    ),
    (
        "Up to six cards go with you into a career: five of yours and one borrowed. They boost training and teach skills.",
        "Tối đa sáu card đi cùng bạn vào career: năm card của bạn và một card mượn. Chúng tăng hiệu quả huấn luyện và dạy skill.",
    ),
    (
        "Card rarity, best first. A maxed SR usually beats an SSR at LB0.",
        "Độ hiếm của card, tốt nhất đứng đầu. Một card SR max limit break thường mạnh hơn một card SSR ở LB0.",
    ),
    (
        "Merging copies of a card raises its level cap. LB0 is one copy; LB4, also called MLB, is fully limit broken.",
        "Gộp các bản sao của một card để nâng giới hạn cấp. LB0 là một bản; LB4, còn gọi là MLB, là limit break tối đa.",
    ),
    (
        "Max limit break (LB4): the card at full strength.",
        "Max limit break (LB4): card ở sức mạnh tối đa.",
    ),
    (
        "A card borrowed from another player for one career. It can be any card, at their LB.",
        "Card mượn từ người chơi khác cho một career. Có thể là bất kỳ card nào, ở mức LB của họ.",
    ),
    (
        "A card or event offering a skill at a discount: 10/20/30/35/40% off at levels 1–5.",
        "Card hoặc event giảm giá một skill: giảm 10/20/30/35/40% ở cấp hint 1–5.",
    ),
    (
        "Earned during a career and spent on skills at the end.",
        "Kiếm được trong career và dùng để mua skill ở cuối.",
    ),
    (
        "Ordinary and stronger skills. A gold skill needs its white version first.",
        "Skill thường và skill mạnh hơn. Skill gold thường cần có bản white trước.",
    ),
    (
        "A passive skill that adds stats when its condition fits (ground, weather, season, racecourse). It needs no Wit check and can push a stat past 1200.",
        "Skill bị động tăng chỉ số khi khớp điều kiện (mặt sân, thời tiết, mùa, trường đua). Không cần xét Wit check và có thể đẩy chỉ số vượt mốc 1200.",
    ),
    (
        "Each outfit's own skill. As a parent, an uma can pass a weaker copy on.",
        "Skill riêng của mỗi outfit. Khi làm parent, uma có thể truyền lại một bản yếu hơn.",
    ),
    (
        "A stronger version of a skill some umas can unlock during a career by meeting its conditions.",
        "Phiên bản mạnh hơn của một skill mà một số uma có thể mở khóa trong career khi đạt đủ điều kiện.",
    ),
    (
        "The roll every non-green skill makes to fire: max(20, 100 − 9000 / Wit) %.",
        "Xác suất kích hoạt của mọi skill không phải green skill: max(20, 100 − 9000 / Wit) %.",
    ),
    (
        "How long a skill lasts in a 1000 m race; it scales with the distance (2.4 s becomes 5.76 s at 2400 m).",
        "Thời gian hiệu lực gốc của skill ở cự ly 1000 m; thời lượng này tăng theo cự ly đua (2.4 giây thành 5.76 giây ở cự ly 2400 m).",
    ),
    (
        "How soon a skill can fire again: usually never in the same race; some can, after 30 s × distance / 1000.",
        "Thời gian hồi để skill có thể kích hoạt lại: đa phần không thể kích hoạt lần hai trong cùng cuộc đua; một số skill có thể sau 30 s × cự ly / 1000.",
    ),
    (
        "Early race (first sixth), mid race (to two thirds), late race and last spurt (last sixth). Skills often fire only in one.",
        "Các giai đoạn cuộc đua: early race (1/6 đầu), mid race (đến 2/3), late race và last spurt (1/6 cuối). Skill thường chỉ kích hoạt trong một giai đoạn nhất định.",
    ),
    (
        "Where the last spurt starts, at two thirds of the race: acceleration skills that fire here win races.",
        "Khu vực bắt đầu last spurt, ở mốc 2/3 cuộc đua: các skill gia tốc kích hoạt tại đây quyết định chiến thắng.",
    ),
    (
        "The final push from two thirds of the race, at top speed if she has the HP for it.",
        "Giai đoạn tăng tốc bứt phá từ mốc 2/3 cuộc đua, chạy ở tốc độ tối đa nếu uma còn đủ HP.",
    ),
    (
        "Running the whole last spurt at top speed. It needs enough HP, which comes from Stamina.",
        "Chạy trọn vẹn toàn bộ giai đoạn last spurt ở tốc độ tối đa. Cần đủ HP, đến từ Stamina.",
    ),
    (
        "A speed skill that fires just before the spurt and lasts into it, so the spurt starts faster.",
        "Skill tốc độ kích hoạt ngay trước vạch spurt và kéo dài sang spurt, giúp khởi đầu giai đoạn spurt ở tốc độ cao hơn.",
    ),
    (
        "An acceleration skill that fires at a random point in the late race, so it isn't always useful.",
        "Skill gia tốc kích hoạt ở một điểm ngẫu nhiên trong late race, do đó không phải lúc nào cũng mang lại hiệu quả.",
    ),
    (
        "How umas hold their place in the early and mid race, by switching between speed modes.",
        "Cơ chế duy trì vị trí của các uma trong early race và mid race thông qua chuyển đổi các chế độ tốc độ.",
    ),
    (
        "A position-keep mode that slows an uma that is too close to the leaders.",
        "Chế độ duy trì vị trí làm chậm uma khi chạy quá sát nhóm dẫn đầu.",
    ),
    (
        "When an uma gets over-eager in the early or mid race: she burns HP 1.6 times as fast for up to 12 s. Higher Wit makes it rarer.",
        "Khi uma quá hăng ở early race hoặc mid race: tiêu hao HP nhanh gấp 1.6 lần trong tối đa 12 giây. Chỉ số Wit cao hơn sẽ giúp giảm tỷ lệ bị rushed.",
    ),
    (
        "Front Runners side by side early in the race fight for the lead: faster, but they burn HP.",
        "Các Front Runner chạy cạnh nhau ở đầu cuộc đua tranh giành vị trí dẫn đầu: chạy nhanh hơn nhưng tiêu hao HP nhanh hơn.",
    ),
    (
        "Umas side by side on the final straight push each other: more speed, from Guts.",
        "Các uma chạy sát cạnh nhau trên đoạn thẳng cuối thúc đẩy lẫn nhau: tăng thêm tốc độ dựa trên chỉ số Guts.",
    ),
    (
        "A start delay of 0.066 s or more: the uma loses the start's acceleration. Wit doesn't change it.",
        "Xuất phát trễ từ 0.066 giây trở lên: uma mất đi lượng gia tốc ban đầu khi mở cổng. Chỉ số Wit không làm thay đổi điều này.",
    ),
    (
        "A start delay under 0.02 s; worth 1000 points in Team Trials.",
        "Xuất phát cực nhanh với độ trễ dưới 0.02 giây; được thưởng 1000 điểm trong Team Trials.",
    ),
    (
        "How far ahead one uma finishes. One length is 2.5 m.",
        "Khoảng cách một uma về đích trước. Một length là 2.5 m.",
    ),
    (
        "The ground (Firm to Heavy), weather and season of a race. Some skills only work in some conditions.",
        "Mặt sân (Firm đến Heavy), thời tiết và mùa của cuộc đua. Một số skill chỉ hoạt động trong một số điều kiện.",
    ),
    (
        "What a parent passes to the next trainee: blue for stats, pink for aptitudes, green for her unique skill, white for skills and races.",
        "Thứ parent truyền cho trainee kế tiếp: xanh dương cho chỉ số, hồng cho aptitude, xanh lá cho unique skill, trắng cho skill và race.",
    ),
    (
        "A saved, finished uma used as a legacy for a new career. Two parents give their sparks.",
        "Một uma đã hoàn thành và được lưu, dùng làm di sản cho career mới. Hai parent truyền spark của mình.",
    ),
    (
        "The events at the start of April in the Classic and Senior years when parents' sparks can proc.",
        "Sự kiện diễn ra vào đầu tháng 4 năm Classic và Senior, thời điểm các spark của parent có thể kích hoạt.",
    ),
    (
        "How well a parent and her own parents match. It multiplies every spark's chance: × (1 + affinity / 100).",
        "Mức độ hòa hợp giữa parent và các thế hệ trước. Chỉ số này nhân trực tiếp vào tỷ lệ kích hoạt spark: × (1 + affinity / 100).",
    ),
    (
        "An uma's rating grade after a career (G up to SS and beyond), from her stats and skills. SS makes better spark stars.",
        "Xếp hạng đánh giá của uma sau career (từ G đến SS và cao hơn), tính từ chỉ số và skill. Xếp hạng SS cho số sao spark cao hơn.",
    ),
    (
        "The career's training mode, like URA Finale or Grand Concert. Each one trains differently.",
        "Chế độ huấn luyện của career, như URA Finale hay Grand Concert. Mỗi scenario huấn luyện khác nhau.",
    ),
    (
        "A character the scenario favours: her card or outfit earns extra bonuses in that scenario.",
        "Nhân vật được scenario ưu ái: card hoặc outfit của nhân vật đó nhận thêm phần thưởng bổ sung trong scenario.",
    ),
    (
        "A career condition that makes every skill 10% of its base price cheaper.",
        "Điều kiện trạng thái trong career giúp giảm 10% giá gốc của mọi skill.",
    ),
    (
        "July and August of the Classic and Senior years, when every training facility is at its best level.",
        "Tháng 7 và tháng 8 năm Classic và Senior, thời điểm mọi cơ sở huấn luyện đều đạt cấp độ tối đa (cấp 5).",
    ),
    (
        "A monthly player-versus-player event on one course with set conditions: 3v3v3 races over two rounds and a final.",
        "Sự kiện PvP hằng tháng trên một đường đua với điều kiện cố định: các cuộc đua 3v3v3 qua hai vòng đấu và một trận chung kết.",
    ),
    (
        "The two leagues of a Champions Meeting: Open for lower-ranked umas, Graded for any.",
        "Hai hạng đấu của Champions Meeting: Open dành cho các uma xếp hạng thấp hơn, Graded dành cho mọi uma.",
    ),
    (
        "Champions Meeting brackets: 3 wins in one entry of Round 1 puts you in Group A for Round 2.",
        "Nhánh đấu Champions Meeting: 3 trận thắng trong một lượt tham gia ở Vòng 1 sẽ đưa bạn vào Nhánh A ở Vòng 2.",
    ),
    (
        "Your main uma for a PvP event; in Team Trials the top slot of each distance, which scores 10% more.",
        "Uma chủ lực của bạn trong sự kiện PvP; trong Team Trials là ô trên cùng của mỗi cự ly, nhận thêm 10% điểm số.",
    ),
    (
        "Weekly races of your team of umas against other players' teams, scored on placing and skills.",
        "Các cuộc đua hằng tuần giữa đội uma của bạn với đội người chơi khác, chấm điểm dựa trên thứ hạng về đích và skill kích hoạt.",
    ),
    (
        "A ranked player-versus-player event: daily 3v3 races with NPCs, for points.",
        "Sự kiện PvP tính điểm xếp hạng: các cuộc đua 3v3 hằng ngày kèm NPC để tích lũy điểm số.",
    ),
    (
        "What most strong players currently run. The app's ★ marks come from a community sheet of PvP decks, umas and skills per Champions Meeting.",
        "Những gì đa số người chơi mạnh đang dùng. Dấu ★ trong app lấy từ sheet cộng đồng về deck, uma và skill PvP cho từng Champions Meeting.",
    ),
    // Help: the built-in fallback glossary (the terms themselves stay English).
    (
        "A version of an uma, like [Reeling in the Big One]. Each outfit has its own unique skill and aptitudes.",
        "Một phiên bản của uma, như [Reeling in the Big One]. Mỗi outfit có unique skill và aptitude riêng.",
    ),
    (
        "An uma's star rank, 1 to 5. You raise it with shards, and it makes her stronger, including her unique skill.",
        "Hạng sao của uma, từ 1 đến 5. Nâng bằng shard, giúp uma mạnh hơn, kể cả unique skill.",
    ),
    (
        "A letter grade, S down to G, for how well an uma runs on a surface (turf, dirt), a distance and a running style. A or better is what you want; lower grades slow her down.",
        "Điểm chữ từ S xuống G, cho biết uma chạy tốt thế nào trên mặt sân (turf, dirt), cự ly và running style. Nên từ A trở lên; hạng thấp hơn làm uma chậm đi.",
    ),
    (
        "Speed, Stamina, Power, Guts and Wit (wisdom). Training raises them during a career.",
        "Speed, Stamina, Power, Guts và Wit (wisdom). Huấn luyện trong career sẽ tăng các chỉ số này.",
    ),
    (
        "Card rarity, best first.",
        "Độ hiếm của card, tốt nhất đứng đầu.",
    ),
    (
        "A card or event offering a skill at a discount. More hints for the same skill mean a bigger discount.",
        "Card hoặc event giảm giá một skill. Càng nhiều hint cho cùng skill thì càng giảm nhiều.",
    ),
    (
        "The career's training mode, like URA Finale or Unity Cup. Each one trains differently.",
        "Chế độ huấn luyện của career, như URA Finale hay Unity Cup. Mỗi scenario huấn luyện khác nhau.",
    ),
    (
        "A monthly player-versus-player event on one course with set conditions.",
        "Sự kiện PvP hằng tháng trên một đường đua với điều kiện cố định.",
    ),
    (
        "Races of your team of umas against other players' teams.",
        "Các cuộc đua giữa đội uma của bạn với đội của người chơi khác.",
    ),
    (
        "A ranked player-versus-player event.",
        "Sự kiện PvP xếp hạng.",
    ),
    (
        "Running the last stretch at top speed. It needs enough HP, which comes from Stamina.",
        "Chạy đoạn cuối ở tốc độ tối đa. Cần đủ HP, đến từ Stamina.",
    ),
    (
        "When an uma gets over-eager mid-race and burns HP. Wit lowers the chance.",
        "Khi uma quá hăng giữa cuộc đua và tiêu hao HP. Wit giúp giảm khả năng này.",
    ),
    (
        "Card rarity, best first.",
        "Độ hiếm của card, tốt nhất đứng đầu.",
    ),
    (
        "Merging copies of a card raises its level cap. LB0 is one copy; LB4, also called MLB, is fully limit broken.",
        "Gộp các bản sao của một card để nâng giới hạn cấp. LB0 là một bản; LB4, còn gọi là MLB, là limit break tối đa.",
    ),
    (
        "Max limit break (LB4): the card at full strength.",
        "Max limit break (LB4): card ở sức mạnh tối đa.",
    ),
    (
        "Higher levels make a card's effects stronger, up to the cap its LB allows.",
        "Cấp càng cao thì hiệu ứng card càng mạnh, tới giới hạn mà LB cho phép.",
    ),
    (
        "A card borrowed from another player for one career. It can be any card, at their LB.",
        "Card mượn từ người chơi khác cho một career. Có thể là bất kỳ card nào, ở LB của họ.",
    ),
    (
        "A card or event offering a skill at a discount. More hints for the same skill mean a bigger discount.",
        "Card hoặc event giảm giá một skill. Càng nhiều hint cho cùng skill thì càng giảm nhiều.",
    ),
    (
        "Earned during a career and spent on skills at the end.",
        "Kiếm được trong career và dùng để mua skill ở cuối.",
    ),
    (
        "Ordinary and stronger skills. A gold skill usually needs its white version first.",
        "Skill thường và skill mạnh hơn. Skill gold thường cần có bản white trước.",
    ),
    (
        "Each outfit's own skill. As a parent, an uma can pass a weaker copy on.",
        "Skill riêng của mỗi outfit. Khi làm parent, uma có thể truyền lại một bản yếu hơn.",
    ),
    (
        "A stronger version of a skill some umas can unlock during a career by meeting its conditions.",
        "Phiên bản mạnh hơn của một skill mà một số uma có thể mở khóa trong career khi đạt điều kiện.",
    ),
    (
        "What a parent passes to the next trainee: blue for stats, pink for aptitudes, green for her unique skill, white for skills and races.",
        "Thứ parent truyền cho trainee kế tiếp: xanh dương cho chỉ số, hồng cho aptitude, xanh lá cho unique skill, trắng cho skill và race.",
    ),
    (
        "A saved, finished uma used as a legacy for a new career. Two parents give their sparks.",
        "Một uma đã hoàn thành và được lưu, dùng làm di sản cho career mới. Hai parent truyền spark của mình.",
    ),
    (
        "The career's training mode, like URA Finale or Unity Cup. Each one trains differently.",
        "Chế độ huấn luyện của career, như URA Finale hay Unity Cup. Mỗi scenario huấn luyện khác nhau.",
    ),
    (
        "A monthly player-versus-player event on one course with set conditions.",
        "Sự kiện PvP hằng tháng trên một đường đua với điều kiện cố định.",
    ),
    (
        "Races of your team of umas against other players' teams.",
        "Các cuộc đua giữa đội uma của bạn với đội của người chơi khác.",
    ),
    (
        "A ranked player-versus-player event.",
        "Sự kiện PvP xếp hạng.",
    ),
    (
        "What most strong players currently run. The app's ★ marks come from a community sheet of PvP decks, umas and skills per Champions Meeting.",
        "Những gì đa số người chơi mạnh đang dùng. Dấu ★ trong app lấy từ sheet cộng đồng về deck, uma và skill PvP cho từng Champions Meeting.",
    ),
    (
        "How far ahead one uma finishes. One length is 2.5 m.",
        "Khoảng cách một uma về đích trước. Một length là 2.5 m.",
    ),
    (
        "Running the last stretch at top speed. It needs enough HP, which comes from Stamina.",
        "Chạy đoạn cuối ở tốc độ tối đa. Cần đủ HP, đến từ Stamina.",
    ),
    (
        "When an uma gets over-eager mid-race and burns HP. Wit lowers the chance.",
        "Khi uma quá hăng giữa cuộc đua và tiêu hao HP. Wit giúp giảm khả năng này.",
    ),
    (
        "The ground (Firm to Heavy), weather and season of a race. Some skills only work in some conditions.",
        "Mặt sân (Firm đến Heavy), thời tiết và mùa của cuộc đua. Một số skill chỉ hoạt động trong một số điều kiện.",
    ),
    // Phase 3: Home tab & shared UI widgets.
    // Home: Widget headers & descriptions.
    ("Continue where you left off", "Tiếp tục nơi bạn dừng lại"),
    (
        "Your latest plans, race and results.",
        "Kế hoạch, cuộc đua và kết quả gần đây nhất.",
    ),
    ("Your stable", "Đội uma của bạn"),
    (
        "How much of the game you own, and who still has potential to unlock.",
        "Bạn sở hữu bao nhiêu phần của game và ai còn potential chưa mở khóa.",
    ),
    ("Support cards by type", "Support card theo loại"),
    (
        "Cards for each stat; brighter segments are stronger, maxed (MLB) SSRs first.",
        "Card cho từng chỉ số; đoạn sáng hơn là mạnh hơn, SSR maxed (MLB) đứng đầu.",
    ),
    ("Who can run where", "Ai có thể chạy ở đâu"),
    (
        "Owned umas with A or better at a distance and a running style. Gaps show at a glance.",
        "Uma sở hữu có hạng A trở lên ở cự ly và running style. Khoảng trống thấy rõ ngay.",
    ),
    ("Uma of the day", "Uma trong ngày"),
    (
        "A different one of yours each day.",
        "Mỗi ngày một uma khác nhau của bạn.",
    ),
    ("Trainer card", "Thẻ trainer"),
    (
        "Badges for what you've done here.",
        "Huy hiệu cho những gì bạn đã làm tại đây.",
    ),
    (
        "Your best cards for the next CM",
        "Card tốt nhất cho CM tới",
    ),
    (
        "Owned cards the community meta sheet backs most for the next CM's top style. Community meta: opinion, not game data.",
        "Card sở hữu được sheet meta cộng đồng đề xuất nhiều nhất cho style hàng đầu của CM tới. Meta cộng đồng: ý kiến, không phải dữ liệu game.",
    ),
    ("Missing pieces", "Mảnh ghép còn thiếu"),
    (
        "Cards in the community meta sheet's decks for the next CM that you don't own yet. Community meta: opinion, not game data.",
        "Card trong deck của sheet meta cộng đồng cho CM tới mà bạn chưa sở hữu. Meta cộng đồng: ý kiến, không phải dữ liệu game.",
    ),
    ("Did you know?", "Bạn có biết?"),
    (
        "A game fact or term, with where it comes from. A new one each day.",
        "Một sự thật hoặc thuật ngữ game cùng nguồn gốc. Mỗi ngày một điều mới.",
    ),
    // Home: Hero header & days.
    ("Good morning", "Chào buổi sáng"),
    ("Good afternoon", "Chào buổi chiều"),
    ("Good evening", "Chào buổi tối"),
    ("Hello, night owl", "Cú đêm chào bạn"),
    ("Sunday", "Chủ nhật"),
    ("Monday", "Thứ hai"),
    ("Tuesday", "Thứ ba"),
    ("Wednesday", "Thứ tư"),
    ("Thursday", "Thứ năm"),
    ("Friday", "Thứ sáu"),
    ("Saturday", "Thứ bảy"),
    ("January", "Tháng 1"),
    ("February", "Tháng 2"),
    ("March", "Tháng 3"),
    ("April", "Tháng 4"),
    ("May", "Tháng 5"),
    ("June", "Tháng 6"),
    ("July", "Tháng 7"),
    ("August", "Tháng 8"),
    ("September", "Tháng 9"),
    ("October", "Tháng 10"),
    ("November", "Tháng 11"),
    ("December", "Tháng 12"),
    ("{0}, {1} {2}", "{0}, {2} {1}"),
    (
        "{0} · {1} umas · {2} support cards",
        "{0} · {1} uma · {2} support card",
    ),
    ("Trainer", "Trainer"),
    ("Plan a career", "Lên kế hoạch career"),
    ("Career → Plan", "Career → Kế hoạch"),
    ("Race two builds", "Đua hai build"),
    (
        "Race two builds against each other",
        "Cho hai build đua với nhau",
    ),
    ("Add pulls", "Thêm lượt quay"),
    (
        "Add new cards, or a card's new limit break",
        "Thêm card mới, hoặc limit break mới của card",
    ),
    ("Look up a skill", "Tra cứu skill"),
    ("Collection → Skills", "Bộ sưu tập → Skill"),
    ("Ask umaLord", "Hỏi umaLord"),
    (
        "Questions about your account in plain English",
        "Đặt câu hỏi về tài khoản bằng ngôn ngữ tự nhiên",
    ),
    (
        "Seiun Sky. ⚙ Settings moves or hides her.",
        "Seiun Sky. ⚙ Cài đặt để chuyển chỗ hoặc ẩn cô ấy.",
    ),
    ("Your collection is empty", "Bộ sưu tập của bạn đang trống"),
    (
        "Load a saved profile, or click the umas and cards you own. Plans and picks need them.",
        "Tải một profile đã lưu hoặc bấm chọn các uma và card bạn sở hữu. Kế hoạch và gợi ý cần chúng.",
    ),
    ("✨ Set up", "✨ Thiết lập"),
    // Home: Champions Meeting section.
    ("Champions Meeting on now", "Champions Meeting đang diễn ra"),
    ("Next Champions Meeting", "Champions Meeting kế tiếp"),
    ("✔ Announced", "✔ Đã công bố"),
    ("≈ Estimated", "≈ Ước tính"),
    (
        "Race your plan's trainee with and without her skills to buy",
        "Cho trainee trong kế hoạch đua thử khi có và không có skill cần mua",
    ),
    ("📋 Continue plan", "📋 Tiếp tục kế hoạch"),
    (
        "Start a new plan with this course and its conditions filled in",
        "Bắt đầu kế hoạch mới với đường đua và điều kiện này được điền sẵn",
    ),
    ("📋 Plan for it", "📋 Lên kế hoạch"),
    ("Announcement", "Thông báo"),
    ("As announced: {}", "Theo thông báo: {}"),
    ("· trained in {}", "· luyện trong {}"),
    ("Won't activate:", "Sẽ không kích hoạt:"),
    (
        "The official announcement turns these skills off for this Champions Meeting. Auto-pick never buys them for it.",
        "Thông báo chính thức tắt các skill này trong Champions Meeting này. Auto-pick sẽ không bao giờ mua chúng.",
    ),
    ("League selection", "Chọn League"),
    ("Round 1", "Vòng 1"),
    ("Ends", "Kết thúc"),
    (
        "Round 1 around {}{}, by Umalator's estimate. The official dates come with the announcement.",
        "Vòng 1 vào khoảng {}{}, theo ước tính của Umalator. Ngày chính thức sẽ có khi có thông báo.",
    ),
    (
        "{}\nShown in your computer's time zone.",
        "{}\nHiển thị theo múi giờ trên máy tính của bạn.",
    ),
    ("Community meta", "Meta cộng đồng"),
    (
        "{}\n{}\nOpinion, not game data. Read {}.",
        "{}\n{}\nÝ kiến, không phải dữ liệu game. Đọc {}.",
    ),
    (
        "The community sheet has nothing for this CM yet.",
        "Sheet cộng đồng chưa có thông tin cho CM này.",
    ),
    ("Recommended stats", "Chỉ số đề xuất"),
    ("Your best {}s for it", "{} tốt nhất của bạn cho kỳ này"),
    (
        "The community sheet's picks you own first (★), then your umas with the best aptitudes for this course and style.",
        "Lựa chọn của sheet cộng đồng mà bạn sở hữu đứng trước (★), sau đó là các uma có aptitude tốt nhất cho đường đua và style này.",
    ),
    (
        "Add umas in Collection to see who fits.",
        "Thêm uma trong Bộ sưu tập để xem ai phù hợp.",
    ),
    (
        "\n⚠ Below B here: she'd be slow without pink sparks from parents.",
        "\n⚠ Dưới hạng B tại đây: cô ấy sẽ chậm nếu không có spark hồng từ parent.",
    ),
    (
        "{} [{}]{}\nClick to plan the CM with her",
        "{} [{}]{}\nBấm để lên kế hoạch CM với cô ấy",
    ),
    ("Your plan", "Kế hoạch của bạn"),
    (
        "No plan for this CM yet. Plan for it fills in the course and conditions.",
        "Chưa có kế hoạch cho CM này. Nút Lên kế hoạch sẽ điền sẵn đường đua và điều kiện.",
    ),
    ("Pick a trainee", "Chọn trainee"),
    ("Trainee: {}", "Trainee: {}"),
    ("Deck: {} of 6 cards", "Deck: {}/6 card"),
    ("Simulated", "Đã mô phỏng"),
    ("Not simulated yet", "Chưa mô phỏng"),
    ("New plan for the {}; {}.", "Kế hoạch mới cho {}; {}."),
    (
        "New plan for the {} ({}): course and conditions filled in. Next, pick a trainee.",
        "Kế hoạch mới cho {} ({}): đã điền đường đua và điều kiện. Tiếp theo, hãy chọn trainee.",
    ),
    // Home: Timeline.
    ("Coming up", "Sắp diễn ra"),
    (
        "The two months around today, day by day: each event runs from its exact start to its exact end, an accent line marks the current time, and every card opens into its dates, conditions and announcement.",
        "Hai tháng quanh hôm nay, theo từng ngày: mỗi sự kiện chạy từ đúng giờ bắt đầu tới đúng giờ kết thúc, một đường nhấn đánh dấu thời điểm hiện tại, và mỗi thẻ mở ra ngày, điều kiện cùng thông báo của nó.",
    ),
    ("All ({})", "Tất cả ({})"),
    ("Show both", "Hiển thị cả 2"),
    (
        "Show both ongoing and ended events (plus upcoming)",
        "Hiển thị cả sự kiện đang diễn ra và đã kết thúc (kèm sắp diễn ra)",
    ),
    (
        "Show only events currently running",
        "Chỉ hiển thị các sự kiện đang diễn ra",
    ),
    (
        "Show only events that have ended",
        "Chỉ hiển thị các sự kiện đã kết thúc",
    ),
    ("{} / {} events", "{0} / {1} sự kiện"),
    ("Search events…", "Tìm sự kiện…"),
    ("Clear the search", "Xoá tìm kiếm"),
    ("Horizontal", "Ngang"),
    ("Vertical", "Dọc"),
    ("📅 Today", "📅 Hôm nay"),
    ("Jump to today's date", "Nhảy tới ngày hôm nay"),
    ("Earlier dates", "Ngày trước"),
    ("Later dates", "Ngày sau"),
    ("No matching events.", "Không có sự kiện nào khớp."),
    ("1 event", "1 sự kiện"),
    ("{} events", "{} sự kiện"),
    ("{}d later", "sau {} ngày"),
    ("Estimated", "Ước tính"),
    ("{} parts", "{} phần"),
    ("Part {}: {} – {}", "Phần {}: {1} – {2}"),
    ("Event details →", "Chi tiết sự kiện →"),
    ("Info ⌃", "Thông tin ⌃"),
    ("Info ⌄", "Thông tin ⌄"),
    ("● Live", "● Đang diễn ra"),
    ("≈ Est.", "≈ Ước tính"),
    ("≈ Estimated", "≈ Ước tính"),
    ("Ends {}", "Kết thúc {}"),
    ("Starts {}", "Bắt đầu {}"),
    ("Ended {}", "Đã kết thúc {}"),
    ("📋 Plan", "📋 Lên kế hoạch"),
    (
        "Start a new plan with this course and its conditions filled in",
        "Tạo kế hoạch mới với đường đua và điều kiện đã điền sẵn",
    ),
    (
        "Nothing announced for the month ahead yet.",
        "Chưa có thông báo nào cho tháng tới.",
    ),
    (
        "The news hasn't been fetched yet (Settings → Data and updates).",
        "Chưa tải tin tức (Cài đặt → Dữ liệu và cập nhật).",
    ),
    ("Today", "Hôm nay"),
    ("Today · {}", "Hôm nay · {}"),
    ("Server: {} UTC", "Máy chủ: {} UTC"),
    ("Ended", "Đã kết thúc"),
    ("✓ Ended", "✓ Đã kết thúc"),
    ("Live now", "Đang diễn ra"),
    ("Upcoming", "Sắp diễn ra"),
    ("Ends", "Kết thúc"),
    ("Part {}", "Phần {}"),
    (
        "⏳ Loading previous 2 months…",
        "⏳ Đang tải 2 tháng trước…",
    ),
    ("⏳ Loading next 2 months…", "⏳ Đang tải 2 tháng sau…"),
    (
        "⏳ Loading the next two months…",
        "⏳ Đang tải hai tháng tiếp theo…",
    ),
    ("← Previous 2 months", "← 2 tháng trước"),
    ("Next 2 months →", "2 tháng sau →"),
    (
        "Load the two months before this window",
        "Tải hai tháng trước cửa sổ này",
    ),
    (
        "Load the two months after this window",
        "Tải hai tháng sau cửa sổ này",
    ),
    (
        "Reached the earliest recorded news",
        "Đã tới tin tức cũ nhất được ghi nhận",
    ),
    (
        "No further events announced or estimated yet",
        "Chưa có sự kiện nào được công bố hay ước tính thêm",
    ),
    (
        "Couldn't load earlier events: {}",
        "Không tải được sự kiện trước đó: {}",
    ),
    ("Click to read the announcement.", "Bấm để đọc thông báo."),
    ("Story and events", "Cốt truyện và sự kiện"),
    ("Story event", "Sự kiện cốt truyện"),
    ("Scouts (banners)", "Tuyển mộ (banner)"),
    ("Character scout", "Tuyển mộ nhân vật"),
    ("Support scout", "Tuyển mộ Support Card"),
    ("Campaigns", "Chiến dịch"),
    ("Mission campaign", "Chiến dịch nhiệm vụ"),
    ("Predicted", "Dự đoán"),
    ("Rerun", "Chạy lại"),
    ("Guaranteed", "Đảm bảo"),
    ("View", "Xem"),
    ("📖 View", "📖 Xem"),
    (
        "Start a new plan with this Umamusume",
        "Tạo kế hoạch mới với Umamusume này",
    ),
    (
        "Open in Collection or Encyclopedia",
        "Mở trong Bộ sưu tập hoặc Bách khoa",
    ),
    (
        "Events grouped by start date: browse past and upcoming columns horizontally, use the accent Today divider to orient yourself, and expand Info for full schedules and conditions.",
        "Sự kiện được nhóm theo ngày bắt đầu: cuộn ngang qua các cột đã qua và sắp tới, dùng đường kẻ Hôm nay để định vị và mở Thông tin để xem đầy đủ lịch trình cùng điều kiện.",
    ),
    (
        "\nEstimated by Umalator: not announced yet",
        "\nƯớc tính bởi Umalator: chưa có thông báo chính thức",
    ),
    // Home: Continue.
    (
        "Nothing to pick up yet. Plans you save, races you simulate and results you log show up here.",
        "Chưa có gì để tiếp tục. Kế hoạch bạn lưu, cuộc đua bạn mô phỏng và kết quả bạn ghi lại sẽ xuất hiện ở đây.",
    ),
    (
        "No saved plans yet: Career → Plan makes one.",
        "Chưa có kế hoạch nào được lưu: Career → Kế hoạch để tạo một kế hoạch.",
    ),
    ("saved {}", "đã lưu {}"),
    ("🏁 Last race:", "🏁 Cuộc đua gần nhất:"),
    (
        "{} won by {} L on average over {} runs.",
        "{0} thắng trung bình {1} L qua {2} lượt chạy.",
    ),
    ("Open", "Mở"),
    ("Latest results", "Kết quả mới nhất"),
    // Home: Stable & Cards by Type & Aptitude.
    ("Umas", "Uma"),
    ("SSR cards", "Thẻ SSR"),
    ("SR cards", "Thẻ SR"),
    ("{0} of {1}", "{0} / {1}"),
    (
        "You own {} of the {} {} released on Global ({}%).",
        "Bạn sở hữu {0} trong số {1} {2} đã phát hành trên Global ({3}%).",
    ),
    ("Potential to raise ({})", "Potential cần nâng ({})"),
    (
        "Umas with skills still locked behind potential, highest stars first. Click one to see which.",
        "Uma còn skill bị khóa sau potential, xếp theo sao cao nhất trước. Bấm vào để xem chi tiết.",
    ),
    (
        "Every uma is at P5. Nice!",
        "Mọi uma đều đã đạt P5. Tuyệt vời!",
    ),
    ("+{} more", "+{} nữa"),
    ("No support cards yet.", "Chưa có support card nào."),
    ("SSR, maxed", "SSR, maxed"),
    ("SR, maxed", "SR, maxed"),
    (
        "{}: SSR maxed {} · other SSR {} · SR maxed {} · other SR {}",
        "{}: SSR maxed {} · SSR khác {} · SR maxed {} · SR khác {}",
    ),
    ("nobody with A or better yet", "chưa có ai đạt A trở lên"),
    (
        "No one yet for: {}. Pink sparks from parents can raise an aptitude.",
        "Chưa có ai cho: {}. Spark hồng từ parent có thể nâng aptitude.",
    ),
    // Home: Uma of the Day & Trainer Card.
    (
        "Add umas to meet one each day.",
        "Thêm uma để gặp một bạn mỗi ngày.",
    ),
    ("Another one", "Người khác"),
    ("Best at {}", "Tốt nhất ở {}"),
    ("Unique", "Unique"),
    ("📋 Plan with her", "📋 Lên kế hoạch với cô ấy"),
    ("trainer since {}", "trainer từ {}"),
    ("{0} of {1} badges", "{0}/{1} huy hiệu"),
    ("Earned: {}", "Đã đạt: {}"),
    ("To earn it: {}", "Để đạt được: {}"),
    ("Stable of 50", "Đội 50 uma"),
    ("Own 50 umas", "Sở hữu 50 uma"),
    ("Hundred cards", "Một trăm card"),
    ("Own 100 support cards", "Sở hữu 100 support card"),
    ("Full house", "Bộ sưu tập đủ loại"),
    (
        "A maxed (MLB) SSR of every stat type: Speed, Stamina, Power, Guts and Wit",
        "Một SSR max (MLB) của mỗi loại chỉ số: Speed, Stamina, Power, Guts và Wit",
    ),
    ("Unlocked", "Mở khóa"),
    ("10 umas at Potential 5", "10 uma đạt Potential 5"),
    ("Five stars", "Năm sao"),
    ("A 5★ uma", "Một uma 5★"),
    ("First CM plan", "Kế hoạch CM đầu tiên"),
    (
        "Save a plan for a Champions Meeting",
        "Lưu một kế hoạch cho Champions Meeting",
    ),
    ("First race", "Cuộc đua đầu tiên"),
    (
        "Race a build in the simulator",
        "Cho một build đua trong trình mô phỏng",
    ),
    ("On the record", "Ghi vào kỷ lục"),
    (
        "Log a real result on Career → Results",
        "Ghi lại một kết quả thực tế ở Career → Kết quả",
    ),
    // Home: Showcase & Wishlist.
    (
        "The community sheet has nothing for the next CM yet.",
        "Sheet cộng đồng chưa có thông tin cho CM kế tiếp.",
    ),
    ("For the {} as a {}", "Cho {} ở vị trí {}"),
    (
        "None of the sheet's core cards for it are in your collection yet: see Missing pieces.",
        "Chưa có card cốt lõi nào của sheet trong bộ sưu tập: xem mục Mảnh ghép còn thiếu.",
    ),
    (
        "You own every card in the sheet's decks for the {}.",
        "Bạn sở hữu tất cả card trong các deck của sheet cho {}.",
    ),
    // Shared UI widgets (ui_util.rs).
    ("🔍 Type to search…", "🔍 Nhập để tìm kiếm…"),
    (
        "…more; keep typing to narrow it down",
        "…còn nữa; tiếp tục nhập để thu hẹp kết quả",
    ),
    ("No match.", "Không tìm thấy."),
    ("Clear", "Xóa"),
    ("Turn off this section's filters", "Tắt bộ lọc của phần này"),
    ("Remove this filter", "Bỏ bộ lọc này"),
    ("Reset all ({})", "Đặt lại tất cả ({})"),
    ("Turn off every filter", "Tắt toàn bộ bộ lọc"),
    ("Click to sort by {}.", "Bấm để sắp xếp theo {}."),
    ("☰ Columns", "☰ Cột"),
    ("Show or hide columns", "Hiện hoặc ẩn cột"),
    ("Dismiss", "Bỏ qua"),
    ("Undo", "Hoàn tác"),
    ("Back to {}", "Quay lại {}"),
    // Collection: the page and its three sub-tabs.
    ("📚 Collection", "📚 Bộ sưu tập"),
    ("🐴 Umas  {}", "🐴 Uma  {}"),
    ("The umas you own", "Các uma bạn sở hữu"),
    ("🃏 Support cards  {}", "🃏 Support card  {}"),
    ("The support cards you own", "Các support card bạn sở hữu"),
    ("⚡ Skills", "⚡ Skill"),
    (
        "Every skill in the game, and which ones you can get",
        "Mọi skill trong game, và những skill bạn có thể có",
    ),
    ("＋ Add cards", "＋ Thêm card"),
    (
        "Add cards you just pulled, or raise the limit break and level of cards you have",
        "Thêm card vừa quay được, hoặc nâng limit break và level của card bạn đang có",
    ),
    ("＋ Add umas", "＋ Thêm uma"),
    (
        "Click the umas you own, and set their stars and potential",
        "Bấm chọn các uma bạn sở hữu, rồi đặt số sao và potential",
    ),
    (
        "Click an uma to see her aptitudes, stats, skills and events. Hover one for the numbers; filter on the left, e.g. A or better at Long.",
        "Bấm một uma để xem aptitude, chỉ số, skill và sự kiện của cô ấy. Rê chuột để xem nhanh các con số; lọc ở bên trái, ví dụ A trở lên ở Long.",
    ),
    (
        "Click a card for its effects at your level, the skills it can teach and its events. Hover one to use it in your plan or compare two.",
        "Bấm một card để xem hiệu ứng ở level của bạn, các skill nó có thể dạy và sự kiện của nó. Rê chuột để dùng trong kế hoạch hoặc so sánh hai card.",
    ),
    (
        "Every skill on the Global server, and the umas and cards you own that give it. Pick a course on the left to see which can activate there.",
        "Mọi skill trên server Global, cùng các uma và card bạn sở hữu có thể cho skill đó. Chọn một cự ly ở bên trái để xem skill nào kích hoạt được ở đó.",
    ),
    // Collection: the shared kit.
    ("Show the filters", "Hiện bộ lọc"),
    ("{} filter{} on", "{0} bộ lọc{1} đang bật"),
    ("{}: click to show the filters", "{}: bấm để hiện bộ lọc"),
    ("Filters", "Bộ lọc"),
    (
        "Fold the filters away, for more room",
        "Thu gọn bộ lọc để có thêm chỗ",
    ),
    ("Clear the search", "Xóa tìm kiếm"),
    ("Quick views", "Chế độ xem nhanh"),
    (
        "One click sets the filters below. Click it again to clear them. Save your own with the link underneath.",
        "Một bấm để đặt bộ lọc bên dưới. Bấm lại để xóa. Lưu bộ lọc của riêng bạn bằng liên kết phía dưới.",
    ),
    (
        "Your saved view. Right-click to delete it.",
        "Chế độ xem bạn đã lưu. Bấm chuột phải để xóa.",
    ),
    ("🗑 Delete this view", "🗑 Xóa chế độ xem này"),
    ("Name this view", "Đặt tên chế độ xem"),
    ("Save", "Lưu"),
    ("Cancel", "Hủy"),
    (
        "＋ Save these filters as a view…",
        "＋ Lưu bộ lọc này thành chế độ xem…",
    ),
    (
        "Keep the filters you've set as a one-click view",
        "Lưu bộ lọc bạn đã đặt thành chế độ xem một bấm",
    ),
    ("Sort", "Sắp xếp"),
    (
        "Highest first (Z to A for names). Click for lowest first.",
        "Cao nhất trước (Z đến A với tên). Bấm để thấp nhất trước.",
    ),
    (
        "Lowest first (A to Z for names). Click for highest first.",
        "Thấp nhất trước (A đến Z với tên). Bấm để cao nhất trước.",
    ),
    ("All {0} {1}", "Tất cả {0} {1}"),
    ("Showing {0} of {1} {2}", "Hiện {0} / {1} {2}"),
    ("umas", "uma"),
    ("support cards", "support card"),
    (
        "Small pictures: more on screen",
        "Ảnh nhỏ: hiện được nhiều hơn",
    ),
    ("Medium pictures", "Ảnh vừa"),
    ("Large pictures", "Ảnh lớn"),
    // Collection: Umas.
    ("any", "bất kỳ"),
    ("A or better", "A trở lên"),
    ("Has an evolved skill", "Có skill tiến hóa"),
    ("Released in the last 60 days", "Ra mắt trong 60 ngày qua"),
    (
        "🔍 Search name, outfit or note (Ctrl+F)",
        "🔍 Tìm tên, outfit hoặc ghi chú (Ctrl+F)",
    ),
    (
        "Maxed: every potential skill unlocked",
        "Max: mọi skill potential đã mở khóa",
    ),
    ("P5 · maxed", "P5 · max"),
    ("{} uma{}", "{0} uma{1}"),
    ("Plan a career with her", "Lên kế hoạch career với cô ấy"),
    (
        "📋 Plan a career with her",
        "📋 Lên kế hoạch career với cô ấy",
    ),
    ("🔍 Open details", "🔍 Mở chi tiết"),
    (" (maxed)", " (max)"),
    ("A or better: {}", "A trở lên: {}"),
    ("Growth: {}", "Tăng trưởng: {}"),
    (
        "Click for details · right-click for more",
        "Bấm để xem chi tiết · chuột phải để biết thêm",
    ),
    (
        "{} aptitude: S is best, then A, B, C… down to G",
        "Aptitude {}: S tốt nhất, rồi A, B, C… đến G",
    ),
    (
        "Growth: a bonus to what training adds to {}",
        "Growth: phần cộng thêm vào chỉ số {} khi train",
    ),
    ("⧉ Copy as CSV", "⧉ Sao chép CSV"),
    ("▦ Pictures", "▦ Hình ảnh"),
    ("Show art tiles", "Hiện dạng ảnh"),
    ("☰ Table", "☰ Bảng"),
    (
        "Show a sortable table with more columns",
        "Hiện bảng sắp xếp được với nhiều cột hơn",
    ),
    (
        "Copy the rows shown, with the columns shown, to paste into a spreadsheet",
        "Sao chép các dòng và cột đang hiện để dán vào bảng tính",
    ),
    (
        "Copied {} rows. Paste them into a spreadsheet.",
        "Đã sao chép {0} dòng. Dán vào bảng tính.",
    ),
    ("Close", "Đóng"),
    ("Potential 5 (maxed)", "Potential 5 (max)"),
    (
        "All her potential skills are unlocked",
        "Mọi skill potential của cô ấy đã được mở khóa",
    ),
    ("Potential {} of 5", "Potential {} trên 5"),
    (
        "Some of her potential skills are still locked",
        "Một số skill potential của cô ấy vẫn bị khóa",
    ),
    ("On Global since launch", "Có trên Global từ ngày ra mắt"),
    (
        "She was there when the Global server opened, {}.",
        "Cô ấy có mặt từ khi server Global mở, {}.",
    ),
    ("Released {}", "Ra mắt {}"),
    (
        "When she arrived on the Global server.",
        "Khi cô ấy xuất hiện trên server Global.",
    ),
    (
        "Open the Planner with this uma as the trainee",
        "Mở Planner với uma này làm trainee",
    ),
    (
        "No knowledge data for this outfit yet. Rebuild knowledge/data.",
        "Chưa có dữ liệu knowledge cho outfit này. Hãy tạo lại knowledge/data.",
    ),
    ("Base", "Cơ bản"),
    ("INNATE", "INNATE"),
    ("POTENTIAL {}{}", "POTENTIAL {0}{1}"),
    ("  🔒 locked", "  🔒 đã khóa"),
    ("FROM HER EVENTS", "TỪ SỰ KIỆN CỦA CÔ ẤY"),
    ("Needs: {}", "Cần: {}"),
    ("Events ({})", "Sự kiện ({})"),
    ("Option {}", "Lựa chọn {}"),
    ("Outcome", "Kết quả"),
    (
        "Your {} cards can't go in her own deck.",
        "Card {} của bạn không thể nằm trong deck của chính cô ấy.",
    ),
    ("S only", "Chỉ S"),
    ("any grade", "mọi hạng"),
    (
        "{0}: {1}. Click to cycle any → A or better → S only; right-click to clear.",
        "{0}: {1}. Bấm để chuyển mọi hạng → A trở lên → chỉ S; chuột phải để xóa.",
    ),
    ("Surface", "Mặt sân"),
    ("Distance", "Cự ly"),
    ("Style", "Style"),
    ("Track", "Đường đua"),
    ("Aptitudes", "Aptitude"),
    (
        "S and A are ideal. Below A she runs slower there, unless parents' pink sparks raise the grade.",
        "S và A là lý tưởng. Dưới A cô ấy chạy chậm hơn ở đó, trừ khi spark hồng từ parent nâng hạng.",
    ),
    ("Skill", "Skill"),
    ("Growth", "Tăng trưởng"),
    ("Stats", "Chỉ số"),
    (
        "Base: her starting stats. Growth: a bonus to what training adds to that stat.",
        "Base: chỉ số khởi đầu của cô ấy. Growth: phần cộng thêm vào chỉ số đó khi train.",
    ),
    ("Skills", "Skill"),
    (
        "Click a skill to see what it does. Potential skills above her current potential are locked.",
        "Bấm một skill để xem tác dụng. Skill potential trên mức potential hiện tại của cô ấy sẽ bị khóa.",
    ),
    ("Evolved skills", "Skill tiến hóa"),
    (
        "Stronger versions of her skills, unlocked in a career when the conditions are met.",
        "Phiên bản mạnh hơn của skill cô ấy, mở khóa trong career khi đủ điều kiện.",
    ),
    ("Career objectives", "Mục tiêu career"),
    (
        "Goals she must meet during her career. Missing one ends the career early.",
        "Các mục tiêu cô ấy phải đạt trong career. Trượt một mục tiêu sẽ kết thúc career sớm.",
    ),
    (
        "Story events in her career and what each choice gives. Click one to open it.",
        "Sự kiện cốt truyện trong career của cô ấy và phần thưởng của từng lựa chọn. Bấm để mở.",
    ),
    ("Related", "Liên quan"),
    ("Maxed potential", "Potential tối đa"),
    (
        "Umas at P5: every skill of their own unlocked",
        "Uma đạt P5: mọi skill của cô ấy đã mở khóa",
    ),
    ("Needs potential", "Cần nâng potential"),
    (
        "Umas below P5: potential still to raise",
        "Uma dưới P5: vẫn còn potential để nâng",
    ),
    ("Long A+", "Long A+"),
    (
        "Umas with A or better at Long distance",
        "Uma đạt A trở lên ở cự ly Long",
    ),
    ("Dirt A+", "Dirt A+"),
    (
        "Umas with A or better on dirt",
        "Uma đạt A trở lên trên sân Dirt",
    ),
    ("Stars", "Sao"),
    (
        "Star rank, 1–5★. Higher stars make an uma stronger, including her unique skill.",
        "Hạng sao, 1–5★. Sao cao hơn giúp uma mạnh hơn, kể cả skill Unique của cô ấy.",
    ),
    ("Potential", "Potential"),
    (
        "Potential unlocks an uma's own skills, P1 to P5. At P5 all of them can be bought.",
        "Potential mở khóa các skill riêng của uma, P1 đến P5. Ở P5 có thể mua tất cả.",
    ),
    (
        "Click a cell to keep umas graded A or better there; click again for S only; once more to clear. Grades go from S (best) through A, B, C… down to G.",
        "Bấm một ô để giữ các uma đạt A trở lên ở đó; bấm lần nữa để chỉ giữ S; bấm thêm để xóa. Hạng từ S (tốt nhất) qua A, B, C… đến G.",
    ),
    ("More", "Thêm"),
    (
        "Umas whose skills can evolve into stronger versions during a career",
        "Uma có skill có thể tiến hóa thành phiên bản mạnh hơn trong career",
    ),
    (
        "Outfits that came out on Global in the last two months",
        "Outfit ra mắt trên Global trong hai tháng qua",
    ),
    ("No umas match", "Không có uma nào khớp"),
    ("Loosen or clear the filters.", "Nới lỏng hoặc xóa bộ lọc."),
    // Collection: cards.
    ("Type, then rarity and LB", "Loại, rồi độ hiếm và LB"),
    ("Rarity", "Độ hiếm"),
    ("Limit break", "Limit break"),
    ("Level", "Level"),
    ("Card title", "Tên card"),
    ("Release date", "Ngày phát hành"),
    ("Number of skill hints", "Số skill hint"),
    ("Name", "Tên"),
    ("Outfit", "Outfit"),
    (
        "Best fit for the aptitude filter",
        "Phù hợp nhất với bộ lọc aptitude",
    ),
    ("Turf aptitude", "Aptitude Turf"),
    ("Dirt aptitude", "Aptitude Dirt"),
    ("Sprint aptitude", "Aptitude Sprint"),
    ("Mile aptitude", "Aptitude Mile"),
    ("Medium aptitude", "Aptitude Medium"),
    ("Long aptitude", "Aptitude Long"),
    ("Front Runner aptitude", "Aptitude Front Runner"),
    ("Pace Chaser aptitude", "Aptitude Pace Chaser"),
    ("Late Surger aptitude", "Aptitude Late Surger"),
    ("End Closer aptitude", "Aptitude End Closer"),
    ("Speed growth", "Growth Speed"),
    ("Stamina growth", "Growth Stamina"),
    ("Power growth", "Growth Power"),
    ("Guts growth", "Growth Guts"),
    ("Wit growth", "Growth Wit"),
    ("Unique skill", "Skill Unique"),
    ("Uma", "Uma"),
    ("Released", "Ra mắt"),
    (
        "P1 to P5: how many of her own skills are unlocked",
        "P1 đến P5: số skill riêng của cô ấy đã mở khóa",
    ),
    ("Her own skill, from 1★", "Skill riêng của cô ấy, từ 1★"),
    (
        "When this outfit came out on Global",
        "Khi outfit này ra mắt trên Global",
    ),
    ("No cards match", "Không có card nào khớp"),
    (
        "🔍 Search card, uma or note (Ctrl+F)",
        "🔍 Tìm card, uma hoặc ghi chú (Ctrl+F)",
    ),
    ("Maxed SSRs", "SSR max"),
    (
        "SSR cards at max limit break (MLB)",
        "Card SSR đạt limit break tối đa (MLB)",
    ),
    ("Not maxed", "Chưa max"),
    (
        "Cards below MLB: more copies would make them stronger",
        "Card dưới MLB: thêm bản sao sẽ giúp mạnh hơn",
    ),
    ("Teaches a gold", "Dạy skill Gold"),
    (
        "Cards that can teach a gold skill, through a hint or an event",
        "Card có thể dạy skill Gold qua hint hoặc sự kiện",
    ),
    ("Type and rarity", "Loại và độ hiếm"),
    (
        "Which stat the card trains (Pal and Group cards work differently), and its rarity: SSR is the strongest, then SR, then R.",
        "Card train chỉ số nào (card Pal và Group hoạt động khác), và độ hiếm: SSR mạnh nhất, rồi SR, rồi R.",
    ),
    (
        "Merging copies of a card raises its level cap: LB0 to LB4. LB4, called MLB (max limit break), is the card at full strength. The diamonds under each card show its LB.",
        "Gộp bản sao của card để nâng giới hạn level: LB0 đến LB4. LB4, gọi là MLB (max limit break), là card ở trạng thái mạnh nhất. Các viên kim cương dưới mỗi card hiện LB của nó.",
    ),
    ("Below level cap", "Dưới giới hạn level"),
    (
        "Cards you could still level up at their current limit break",
        "Card vẫn có thể nâng level ở limit break hiện tại",
    ),
    ("Teaches…", "Dạy…"),
    (
        "Cards that can teach any of these skills, through a hint or an event. Type part of a skill's name and pick it.",
        "Card có thể dạy bất kỳ skill nào trong số này qua hint hoặc sự kiện. Nhập một phần tên skill rồi chọn.",
    ),
    ("💡 Type a skill name", "💡 Nhập tên skill"),
    (
        "None of your cards teach a skill like that.",
        "Không card nào của bạn dạy skill như vậy.",
    ),
    ("Stop filtering by this skill", "Bỏ lọc theo skill này"),
    (
        "Cards that teach any of these.",
        "Card dạy bất kỳ skill nào trong số này.",
    ),
    ("Gold skills only", "Chỉ skill Gold"),
    (
        "Only cards that can teach a gold skill; the box above then suggests gold skills only",
        "Chỉ card có thể dạy skill Gold; ô phía trên khi đó chỉ gợi ý skill Gold",
    ),
    ("Effect minimums", "Mức tối thiểu của hiệu ứng"),
    (
        "Cards whose effect, at the level you own them, is at least this much. For example Friendship ≥ 25.",
        "Card có hiệu ứng, ở level bạn sở hữu, đạt ít nhất mức này. Ví dụ Friendship ≥ 25.",
    ),
    ("Remove this minimum", "Xóa mức tối thiểu này"),
    ("＋ Add a minimum", "＋ Thêm mức tối thiểu"),
    ("Scenario link", "Liên kết scenario"),
    (
        "In some training scenarios, cards of certain characters (linked characters) get a bonus, and some teach a gold skill through the scenario's events. From knowledge/scenarios.json.",
        "Trong một số scenario train, card của nhân vật nhất định (nhân vật liên kết) được bonus, và một số dạy skill Gold qua sự kiện của scenario. Từ knowledge/scenarios.json.",
    ),
    ("Any scenario", "Mọi scenario"),
    ("Linked in {}", "Liên kết trong {}"),
    ("Linked in {} ({} umas)", "Liên kết trong {0} ({1} uma)"),
    (
        "Max limit break (LB4): the card at full strength",
        "Max limit break (LB4): card ở trạng thái mạnh nhất",
    ),
    ("Limit break {} of 4", "Limit break {0} trên 4"),
    ("MLB · max limit break", "MLB · max limit break"),
    ("{} card{}", "{0} card{1}"),
    (
        "Use in the current plan's deck",
        "Dùng trong deck của kế hoạch hiện tại",
    ),
    ("Stop comparing this card", "Ngừng so sánh card này"),
    (
        "Compare: pick two cards to see their effects side by side",
        "So sánh: chọn hai card để xem hiệu ứng cạnh nhau",
    ),
    (
        "📋 Use in the current plan",
        "📋 Dùng trong kế hoạch hiện tại",
    ),
    ("⇄ Stop comparing", "⇄ Ngừng so sánh"),
    ("⇄ Compare with another card", "⇄ So sánh với card khác"),
    ("{} {} · {} · level {} of {}", "{} {} · {} · level {} / {}"),
    ("Teaches {} skills{}", "Dạy {} skill{}"),
    ("{} skills{}", "{} skill{}"),
    ("Teaches {}", "Dạy {}"),
    ("{} ≥ {}", "{} ≥ {}"),
    ("{} {} · released {}", "{} {} · ra mắt {}"),
    ("Level {} / {}", "Level {} / {}"),
    ("Max limit break (MLB)", "Max limit break (MLB)"),
    ("UNIQUE", "UNIQUE"),
    (" ({} gold)", " ({} Gold)"),
    ("Unique effect: {}", "Hiệu ứng Unique: {}"),
    ("The card's title", "Tên card"),
    (
        "SSR is the strongest, then SR, then R",
        "SSR mạnh nhất, rồi SR, rồi R",
    ),
    ("Which stat the card trains", "Card train chỉ số nào"),
    (
        "Limit break: LB0 to LB4 (MLB, full strength)",
        "Limit break: LB0 đến LB4 (MLB, mạnh nhất)",
    ),
    (
        "Level, of the cap at this limit break",
        "Level, so với giới hạn ở limit break này",
    ),
    (
        "{}{}, at the level you own the card",
        "{0}{1}, ở level bạn sở hữu card",
    ),
    (
        "How many skills it can offer as hints",
        "Số skill có thể cung cấp dưới dạng hint",
    ),
    (
        "The extra effect only this card has, and the level it starts at",
        "Hiệu ứng thêm chỉ card này có, và level bắt đầu có",
    ),
    ("Card", "Card"),
    ("Type", "Loại"),
    ("LB", "LB"),
    ("Hints", "Hint"),
    ("Unique effect", "Hiệu ứng Unique"),
    (
        "{} levels below the cap at this limit break",
        "{} level dưới giới hạn ở limit break này",
    ),
    (
        "{}\nNot active yet at your level",
        "{0}\nChưa kích hoạt ở level của bạn",
    ),
    (
        "{} is already in your plan's deck.",
        "{} đã có trong deck kế hoạch của bạn.",
    ),
    (
        "Can't: {} is the trainee, and her own card can't go in her deck.",
        "Không được: {} là trainee, card của chính cô ấy không thể nằm trong deck của cô ấy.",
    ),
    (
        "Your plan's deck already has a {} card; a deck can't hold two cards of the same uma.",
        "Deck kế hoạch của bạn đã có card {}; một deck không thể chứa hai card của cùng một uma.",
    ),
    (
        "Added {} to slot {} of your plan's deck. Career → Plan shows it.",
        "Đã thêm {} vào ô {} trong deck kế hoạch. Career → Kế hoạch sẽ hiện nó.",
    ),
    (
        "Your plan's deck is full. Open Career → Plan to swap a card.",
        "Deck kế hoạch đã đầy. Mở Career → Kế hoạch để đổi card.",
    ),
    ("⇄ Compare", "⇄ So sánh"),
    (
        "{} with… pick another card's ⇄ (hover a tile), or right-click it.",
        "{} với… chọn ⇄ của card khác (rê chuột lên card), hoặc bấm chuột phải.",
    ),
    ("✕ Cancel", "✕ Hủy"),
    ("Compare cards", "So sánh card"),
    ("✖ Close", "✖ Đóng"),
    (
        "Effects at the level you own each card. The higher value is bold.",
        "Hiệu ứng ở level bạn sở hữu từng card. Giá trị cao hơn được in đậm.",
    ),
    ("Skill hints", "Skill hint"),
    ("\nGold: {}", "\nGold: {}"),
    ("Add cards", "Thêm card"),
    (
        "Click a card to set its limit break and level, or click a diamond on a card to save it at that LB.",
        "Bấm một card để đặt limit break và level, hoặc bấm viên kim cương trên card để lưu ở LB đó.",
    ),
    (
        "🔍 Search uma, title or skill hint",
        "🔍 Tìm uma, tên card hoặc skill hint",
    ),
    ("All types", "Mọi loại"),
    ("Owned only", "Chỉ đã sở hữu"),
    (
        "Only cards you have, to raise their LB or level",
        "Chỉ card bạn đã có, để nâng LB hoặc level",
    ),
    ("Not on Global yet", "Chưa có trên Global"),
    (
        "uma.guide lists some cards ahead of their Global release",
        "uma.guide liệt kê một số card trước khi ra mắt trên Global",
    ),
    ("{} cards, newest first", "{} card, mới nhất trước"),
    ("Pick a card on the left.", "Chọn một card ở bên trái."),
    ("Not owned", "Chưa sở hữu"),
    ("Owned: LB{} · Lv {}", "Đã có: LB{} · Lv {}"),
    (
        "{} {} [{}]\n{} card · released {}\n{}\nClick to edit · click a diamond to save at that LB",
        "{} {} [{}]\nCard {} · ra mắt {}\n{}\nBấm để sửa · bấm viên kim cương để lưu ở LB đó",
    ),
    ("Notes (optional)", "Ghi chú (tùy chọn)"),
    ("💾 Update card", "💾 Cập nhật card"),
    ("＋ Add to roster", "＋ Thêm vào roster"),
    ("UmaYu folder not found.", "Không tìm thấy thư mục UmaYu."),
    ("Pick a card first.", "Hãy chọn một card trước."),
    ("No data for that card.", "Không có dữ liệu cho card đó."),
    ("Unknown card type {}", "Loại card không xác định {}"),
    ("Couldn't read {}: {}", "Không đọc được {}: {}"),
    ("Couldn't write {}: {}", "Không ghi được {}: {}"),
    ("{} {} [{}] at {} Lv{}.", "{} {} [{}] ở {} Lv{}."),
    ("Updated", "Đã cập nhật"),
    ("Added", "Đã thêm"),
    (
        " Downloading its art from uma.guide…",
        " Đang tải ảnh từ uma.guide…",
    ),
    (
        "Saved, but the card art couldn't be downloaded; it shows as a placeholder.",
        "Đã lưu, nhưng không tải được ảnh card; ảnh sẽ hiện dạng placeholder.",
    ),
    ("Owned · LB{} Lv{}", "Đã có · LB{} Lv{}"),
    ("The cap at LB{} is {}.", "Giới hạn ở LB{} là {}."),
    ("Skill hints ({})", "Skill hint ({})"),
    ("Skills from events", "Skill từ sự kiện"),
    ("No outcome data.", "Chưa có dữ liệu kết quả."),
    (
        "One of these, at random (odds not in the data):",
        "Một trong số này, ngẫu nhiên (dữ liệu không có tỷ lệ):",
    ),
    ("Other {} cards", "Card {} khác"),
    (
        "No knowledge data for this card yet. Rebuild knowledge/data.",
        "Chưa có dữ liệu knowledge cho card này. Hãy tạo lại knowledge/data.",
    ),
    ("Support effects", "Hiệu ứng support"),
    (
        "What the card adds to training. Green numbers in the last column are what you'd gain by maxing it.",
        "Card cộng thêm gì khi train. Số màu xanh ở cột cuối là phần bạn được thêm nếu max card.",
    ),
    ("Effect", "Hiệu ứng"),
    ("Yours · Lv {}", "Của bạn · Lv {}"),
    ("MLB · Lv {}", "MLB · Lv {}"),
    (
        "An extra effect only this card has, once it reaches the level shown.",
        "Hiệu ứng thêm chỉ card này có, khi đạt level hiển thị.",
    ),
    ("Active · from Lv {}", "Kích hoạt · từ Lv {}"),
    ("Locked until Lv {}", "Khóa đến Lv {}"),
    (
        "{} levels below this LB's cap",
        "{} level dưới giới hạn của LB này",
    ),
    (
        "Not usable when training {}.",
        "Không dùng được khi train {}.",
    ),
    ("📋 Use in plan", "📋 Dùng trong kế hoạch"),
    (
        "Put it in the current plan's deck",
        "Đưa vào deck của kế hoạch hiện tại",
    ),
    ("⇄ Comparing", "⇄ Đang so sánh"),
    ("⇄ Compare", "⇄ So sánh"),
    (
        "Pick it, then another card, to see their effects side by side",
        "Chọn card này, rồi card khác, để xem hiệu ứng cạnh nhau",
    ),
    // Collection: skills.
    ("No skill data", "Không có dữ liệu skill"),
    ("No skills match", "Không có skill nào khớp"),
    (
        "Loosen the filters, or switch to All skills.",
        "Nới lỏng bộ lọc, hoặc chuyển sang Mọi skill.",
    ),
    (
        "🔍 Search name or effect (Ctrl+F)",
        "🔍 Tìm tên hoặc hiệu ứng (Ctrl+F)",
    ),
    ("Golds", "Skill Gold"),
    (
        "Gold skills: stronger, and usually need their white version first",
        "Skill Gold: mạnh hơn, và thường cần mua bản White trước",
    ),
    ("Recovery", "Hồi máu"),
    ("Skills that restore HP", "Skill hồi HP"),
    ("Speed boosts", "Tăng Speed"),
    ("Skills that raise speed", "Skill tăng Speed"),
    (
        "White skills are the ordinary ones. Gold skills are stronger and usually need their white version first. Unique and evolved skills belong to particular umas.",
        "Skill White là skill thường. Skill Gold mạnh hơn và thường cần bản White trước. Skill Unique và tiến hóa thuộc về từng uma cụ thể.",
    ),
    ("What it does", "Tác dụng"),
    (
        "Speed Boost raises speed; Acceleration helps reach top speed sooner; Recovery restores HP; Passive raises stats; Debuff hinders rivals; Lane Effect and Vision change how she moves through the field.",
        "Speed Boost tăng Speed; Acceleration giúp đạt tốc độ tối đa sớm hơn; Recovery hồi HP; Passive tăng chỉ số; Debuff cản trở đối thủ; Lane Effect và Vision thay đổi cách cô ấy di chuyển trên đường đua.",
    ),
    ("Works for", "Phù hợp với"),
    (
        "Many skills only work for one running style, distance or surface. Pick one to hide skills locked to something else. Click again to clear.",
        "Nhiều skill chỉ dùng được cho một running style, cự ly hoặc mặt sân. Chọn một để ẩn skill bị khóa cho thứ khác. Bấm lại để xóa.",
    ),
    ("Course", "Cự ly đua"),
    (
        "Pick a Champions Meeting or a course to keep only skills whose conditions can be met there, by the race simulator's own check. A CM also marks the skills it turns off.",
        "Chọn một Champions Meeting hoặc một cự ly để chỉ giữ skill có điều kiện thỏa được ở đó, theo chính bước kiểm tra của trình mô phỏng. CM cũng đánh dấu các skill bị tắt.",
    ),
    (
        "The simulator's data isn't loaded.",
        "Chưa tải dữ liệu của trình mô phỏng.",
    ),
    ("📋 Your plan's course", "📋 Cự ly của kế hoạch"),
    ("your plan's course", "cự ly của kế hoạch"),
    ("Any course…", "Mọi cự ly…"),
    ("Conditions", "Điều kiện"),
    (
        "Checking which skills can activate on {}…",
        "Đang kiểm tra skill nào kích hoạt được trên {}…",
    ),
    (
        " Struck-through skills are turned off in the {}.",
        " Skill bị gạch ngang bị tắt trong {}.",
    ),
    (
        "Only skills that can activate on {} (simulator check).{}",
        "Chỉ skill có thể kích hoạt trên {} (trình mô phỏng kiểm tra).{}",
    ),
    ("Ones I can get ({available})", "Skill tôi có thể lấy ({0})"),
    ("All skills ({total})", "Mọi skill ({0})"),
    ("{} skills", "{} skill"),
    ("Showing {}", "Hiện {}"),
    ("For {}", "Dành cho {}"),
    ("Activates on {}", "Kích hoạt trên {}"),
    ("Game order", "Thứ tự trong game"),
    ("SP cost", "Giá SP"),
    ("Sources you own", "Nguồn bạn sở hữu"),
    (
        "Gain on the plan's course",
        "Lợi ích trên cự ly của kế hoạch",
    ),
    (
        "Its colour shows its rarity: white, gold, or pink for unique and evolved",
        "Màu cho biết độ hiếm: trắng, vàng, hoặc hồng cho Unique và tiến hóa",
    ),
    (
        "Skill points it costs before hint discounts",
        "Điểm skill phải trả trước khi giảm giá nhờ hint",
    ),
    ("Its effect at base strength", "Hiệu ứng ở mức cơ bản"),
    ("When", "Khi nào"),
    (
        "When it triggers, from uma.guide's summary. Hover a cell for all of it.",
        "Khi nào kích hoạt, theo tóm tắt của uma.guide. Rê chuột lên ô để xem đầy đủ.",
    ),
    ("Only for", "Chỉ dành cho"),
    (
        "The running style, distance or surface it's locked to; blank means any",
        "Running style, cự ly hoặc mặt sân bị khóa; trống nghĩa là mọi",
    ),
    ("From", "Từ"),
    (
        "Umas and cards you own that can give you this skill. Hover for names.",
        "Uma và card bạn sở hữu có thể cho skill này. Rê chuột để xem tên.",
    ),
    ("Gain", "Lợi ích"),
    (
        "Lengths it gains on your plan's course, from the planner's skill simulation",
        "Số length được thêm trên cự ly của kế hoạch, theo mô phỏng skill của planner",
    ),
    ("What the skill does", "Skill làm gì"),
    (
        "White, gold, unique, inherited unique (from a parent) or evolved",
        "White, Gold, Unique, inherited unique (từ parent) hoặc tiến hóa",
    ),
    (
        "Turned off in the {}: it won't activate there.",
        "Bị tắt trong {}: sẽ không kích hoạt ở đó.",
    ),
    (
        "The simulator can't check this skill (most are scenario skills), so it stays in the list.",
        "Trình mô phỏng không kiểm tra được skill này (phần lớn là skill scenario), nên nó vẫn ở trong danh sách.",
    ),
    ("Wit check", "Kiểm tra Wit"),
    (
        "Whether it triggers depends partly on Wit",
        "Việc kích hoạt một phần phụ thuộc vào Wit",
    ),
    ("{} rating", "{} rating"),
    ("On {} ({} m)", "Trên {} ({} m)"),
    (
        "Evaluation points: what it adds to an uma's rank when learned (uma.guide's data). The game also scales skills tied to a distance or style by her aptitude.",
        "Điểm đánh giá: phần cộng vào rank của uma khi học (dữ liệu uma.guide). Game còn nhân skill gắn với cự ly hoặc style theo aptitude của cô ấy.",
    ),
    ("Tier list: CM {} · TT {}", "Tier list: CM {} · TT {}"),
    ("Only for: {}", "Chỉ dành cho: {}"),
    ("⚠ Turned off in the {}.", "⚠ Bị tắt trong {}."),
    ("the Race sim's course", "cự ly của Race sim"),
    ("🏁 Test on a course", "🏁 Thử trên một cự ly"),
    (
        "Open the Race sim on {}: Uma 1 without this skill, Uma 2 with it",
        "Mở Race sim trên {}: Uma 1 không có skill này, Uma 2 có",
    ),
    (
        "Lasts {} s per 1000 m: a race scales it by its distance ÷ 1000, as the simulator does.",
        "Kéo dài {} s mỗi 1000 m: cuộc đua nhân theo cự ly ÷ 1000, như trình mô phỏng.",
    ),
    ("Once per race", "Một lần mỗi cuộc đua"),
    (
        "Cooldown {} s (base, before the distance scaling)",
        "Hồi chiêu {} s (cơ bản, trước khi nhân theo cự ly)",
    ),
    (
        "WHEN IT TRIGGERS (uma.guide)",
        "KHI NÀO KÍCH HOẠT (uma.guide)",
    ),
    ("IN-GAME DESCRIPTION", "MÔ TẢ TRONG GAME"),
    ("Raw conditions", "Điều kiện gốc"),
    ("conditions: {}", "điều kiện: {}"),
    ("precondition: {}", "điều kiện trước: {}"),
    ("second activation: {}", "kích hoạt lần hai: {}"),
    ("Upgrade path", "Đường nâng cấp"),
    (
        "A gold (or ◎) skill builds on its white (or ○) version: you buy the lower one first, and its cost counts toward the upgrade.",
        "Skill Gold (hoặc ◎) nâng từ bản White (hoặc ○): mua bản thấp trước, chi phí của nó được tính vào lần nâng cấp.",
    ),
    ("Where you can get it", "Lấy ở đâu"),
    (
        "Nothing you own right now.",
        "Hiện tại bạn chưa có nguồn nào.",
    ),
    ("🔒 LOCKED BEHIND POTENTIAL", "🔒 KHÓA SAU POTENTIAL"),
    ("Sources you don't own ({})", "Nguồn bạn chưa sở hữu ({})"),
    ("the {}", "{}"),
    ("Unique of", "Unique của"),
    ("Innate for", "Bẩm sinh của"),
    ("Potential skill of", "Skill potential của"),
    ("Event of", "Sự kiện của"),
    ("Evolution for", "Tiến hóa cho"),
    ("Hint from", "Hint từ"),
    (" (P{})", " (P{})"),
    (" (from {})", " (từ {})"),
    (
        "Race sim: Uma 2 is Uma 1 plus {}. Press ▶ Run to see what it's worth.",
        "Race sim: Uma 2 là Uma 1 cộng {}. Bấm ▶ Chạy để xem đáng giá bao nhiêu.",
    ),
    // Phase 5: Career and the planner.
    (
        "Plan it → race it → log what happened",
        "Lên kế hoạch → cho đua → ghi lại kết quả",
    ),
    // Career → Plan: the saved plans.
    (
        "New plan: start an empty one. Save the current one first if you want to keep it.",
        "Kế hoạch mới: bắt đầu một kế hoạch trống. Hãy lưu kế hoạch hiện tại trước nếu muốn giữ lại.",
    ),
    (
        "Start an empty plan. Save the current one first if you want to keep it.",
        "Bắt đầu một kế hoạch trống. Hãy lưu kế hoạch hiện tại trước nếu muốn giữ lại.",
    ),
    ("Saved plans", "Kế hoạch đã lưu"),
    (
        "No saved plans yet. Plans you save land in the plans folder.",
        "Chưa có kế hoạch nào được lưu. Kế hoạch bạn lưu sẽ nằm trong thư mục plans.",
    ),
    (
        "Saved plans ({}): click to pick one",
        "Kế hoạch đã lưu ({}): bấm để chọn một kế hoạch",
    ),
    ("＋ New plan", "＋ Kế hoạch mới"),
    (
        "Plans you saved, newest first. Click one to open it. They live in the plans folder as markdown files.",
        "Kế hoạch bạn đã lưu, mới nhất trước. Bấm để mở. Chúng nằm trong thư mục plans dưới dạng file markdown.",
    ),
    (
        "That plan has no app data block (written by hand?). Read it in ⚙ Settings → Data and updates → Browse notes and data files.",
        "Kế hoạch đó không có block dữ liệu của app (viết tay?). Đọc nó ở ⚙ Cài đặt → Dữ liệu và cập nhật → Duyệt ghi chú và file dữ liệu.",
    ),
    // Career → Plan: the title and the steps.
    (
        "Untitled plan (click to name it)",
        "Kế hoạch chưa đặt tên (bấm để đặt tên)",
    ),
    ("💾 Save plan", "💾 Lưu kế hoạch"),
    (
        "Saves it as plans/<date>-<uma>-<purpose>.md, so you can reopen it from the list on the left. Claude can then simulate it and write a recommendation into the file.",
        "Lưu thành plans/<date>-<uma>-<purpose>.md để bạn mở lại từ danh sách bên trái. Sau đó Claude có thể mô phỏng và ghi gợi ý vào file.",
    ),
    ("▶ Simulate", "▶ Mô phỏng"),
    (
        "Race the plan in the Race sim tab: the trainee with her skills to buy against the same build without them, on the plan's course and conditions.",
        "Cho kế hoạch chạy đua ở tab Mô phỏng đua: trainee cùng các skill cần mua đấu với chính build đó không có skill, trên đường đua và điều kiện của kế hoạch.",
    ),
    ("↗ Open Umalator", "↗ Mở Umalator"),
    (
        "Opens the umalator.app website with this build as Uma 1 and Uma 2, on the plan's course and conditions",
        "Mở trang umalator.app với build này ở Uma 1 và Uma 2, trên đường đua và điều kiện của kế hoạch",
    ),
    (
        "Opened Umalator with this build in both slots; change Uma 2 to compare. The link is also on the clipboard.",
        "Đã mở Umalator với build này ở cả hai ô; đổi Uma 2 để so sánh. Link cũng đã được sao chép.",
    ),
    (" Note: {}.", " Lưu ý: {}."),
    ("📋 Copy for Umalator", "📋 Copy cho Umalator"),
    (
        "Copies this build to paste into umalator.app: ▶ UMA → Uma 1 or 2 → import (↑) → Paste from clipboard",
        "Sao chép build này để dán vào umalator.app: ▶ UMA → Uma 1 hoặc 2 → import (↑) → Paste from clipboard",
    ),
    (
        "Build copied. In Umalator open ▶ UMA, pick Uma 1 or 2, then import (↑) → Paste from clipboard.",
        "Đã copy build. Trong Umalator mở ▶ UMA, chọn Uma 1 hoặc 2, rồi import (↑) → Paste from clipboard.",
    ),
    (
        " Left out (Umalator doesn't know them): {}.",
        " Bỏ qua (Umalator không biết các mục này): {}.",
    ),
    (
        "Work down the page in five steps: the goal, a trainee, her target stats, a deck of cards, and the skills to buy. Then save the plan.",
        "Làm lần lượt năm bước trên trang: mục tiêu, trainee, chỉ số mục tiêu, deck card và skill cần mua. Sau đó lưu kế hoạch.",
    ),
    ("Step 1 · Goal", "Bước 1 · Mục tiêu"),
    ("Parent run", "Lượt làm parent"),
    ("Other", "Khác"),
    ("or type, e.g. night race", "hoặc gõ, vd. night race"),
    (
        "The chips edit this text; anything else you type is kept.",
        "Các chip chỉnh sửa văn bản này; nội dung khác bạn gõ vẫn được giữ.",
    ),
    ("Sparks wanted", "Spark mong muốn"),
    ("e.g. Speed 3★, Turf, unique", "vd. Speed 3★, Turf, unique"),
    ("Step 2 · Trainee", "Bước 2 · Trainee"),
    (
        "Step 3 · Target stats and parents",
        "Bước 3 · Chỉ số mục tiêu và parent",
    ),
    ("📝 Notes", "📝 Ghi chú"),
    // Career → Plan: the goal and the meta sheet.
    ("Choose a trainee…", "Chọn trainee…"),
    (
        "SORTED BY APTITUDE FIT FOR THE GOAL ABOVE",
        "SẮP XẾP THEO APTITUDE PHÙ HỢP VỚI MỤC TIÊU Ở TRÊN",
    ),
    (
        "✨ Best fits for this goal:",
        "✨ Phù hợp nhất với mục tiêu này:",
    ),
    (
        "\n★ The meta sheet recommends her for this CM and style.",
        "\n★ Sheet meta gợi ý cô ấy cho CM và style này.",
    ),
    (
        "Below A: {}. Pink sparks from parents raise aptitudes.",
        "Dưới A: {}. Spark hồng từ parent giúp tăng aptitude.",
    ),
    ("doesn't fit this target", "không phù hợp mục tiêu này"),
    ("Pick a trainee first.", "Hãy chọn trainee trước."),
    (
        "The trainee isn't in your roster.",
        "Trainee không có trong roster.",
    ),
    (
        "No knowledge data for this trainee.",
        "Không có dữ liệu knowledge cho trainee này.",
    ),
    (
        "Enter target stats first.",
        "Hãy nhập chỉ số mục tiêu trước.",
    ),
    ("Couldn't save: {}", "Không lưu được: {}"),
    (
        "Anything Claude should know when simulating this plan",
        "Điều gì Claude cần biết khi mô phỏng kế hoạch này",
    ),
    (
        "Parent {} and its key sparks",
        "Parent {} và các spark chính",
    ),
    ("📂 Saved", "📂 Đã lưu"),
    (
        "None saved yet. Add parents to account/parents.md.",
        "Chưa lưu parent nào. Thêm parent vào account/parents.md.",
    ),
    (
        "✨ Pink sparks that would help: {}",
        "✨ Spark hồng sẽ hữu ích: {}",
    ),
    ("Upcoming CM", "CM sắp tới"),
    ("✔ announced\n? estimated", "✔ đã công bố\n? ước tính"),
    ("? estimated", "? ước tính"),
    (
        "✔: announced in the game's news. ?: not announced yet, so Umalator's guess at the date, course and conditions.",
        "✔: đã công bố trong tin tức game. ?: chưa công bố, nên Umalator tự ước tính ngày, đường đua và điều kiện.",
    ),
    (
        "none in knowledge/data/umalator.json; refresh it with tools/update_knowledge.py",
        "không có trong knowledge/data/umalator.json; làm mới bằng tools/update_knowledge.py",
    ),
    (
        "Click again to unlink it (the course and conditions stay).",
        "Bấm lại để bỏ liên kết (đường đua và điều kiện vẫn giữ nguyên).",
    ),
    (
        "Click to fill the goal from it.",
        "Bấm để điền mục tiêu từ CM này.",
    ),
    ("Round 1: {} ({})\n", "Vòng 1: {} ({})\n"),
    (
        "{} skills won't activate in it.\n",
        "{} skill sẽ không kích hoạt trong CM này.\n",
    ),
    (
        "Unlinked the {}; the course and conditions stay.",
        "Đã bỏ liên kết {}; đường đua và điều kiện vẫn giữ nguyên.",
    ),
    (
        "Filled the goal from the {}; {}.",
        "Đã điền mục tiêu từ {}; {}.",
    ),
    (
        "Filled course, distance, surface and conditions from the {} ({}).",
        "Đã điền đường đua, cự ly, mặt sân và điều kiện từ {} ({}).",
    ),
    (
        "{} isn't in Umalator's course list, so set distance and surface by hand",
        "{} không có trong danh sách đường đua của Umalator, nên hãy tự đặt cự ly và mặt sân",
    ),
    (
        "no race in races.json runs on {}, so pick the course by hand if you want one; Open Umalator still uses the preset's course",
        "không có race nào trong races.json chạy trên {}, nên tự chọn đường đua nếu bạn muốn; Open Umalator vẫn dùng đường đua của preset",
    ),
    ("Scenario", "Scenario"),
    ("✨ Auto (Latest: {})", "✨ Tự động (mới nhất: {})"),
    (
        "Picked automatically: the latest active training scenario from game data.",
        "Tự chọn: scenario huấn luyện mới nhất đang hoạt động theo dữ liệu game.",
    ),
    (
        "Modeled from the latest scenario until this one has its own data.",
        "Mô phỏng theo scenario mới nhất cho tới khi scenario này có dữ liệu riêng.",
    ),
    ("Auto (latest): {}", "Tự động (mới nhất): {}"),
    ("Scenario: {}", "Scenario: {}"),
    ("\nLinked: {}. {}", "\nLiên kết: {}. {}"),
    (
        "\nPicked automatically: the scenario of the next Champions Meeting (uma.guide).",
        "\nTự chọn: scenario của Champions Meeting kế tiếp (uma.guide).",
    ),
    (
        "you own no linked cards",
        "bạn không sở hữu card liên kết nào",
    ),
    ("you own linked: {}", "bạn sở hữu card liên kết: {}"),
    ("Target", "Mục tiêu"),
    ("{} ({}), turns {}", "{} ({}), cua {}"),
    (
        "Clear the course (unlinks the CM too)",
        "Xóa đường đua (cũng bỏ liên kết CM)",
    ),
    ("{} (no race matches)", "{} (không có race khớp)"),
    ("🔍 search race or track", "🔍 tìm race hoặc track"),
    // Career → Plan: the meta sheet.
    (
        "📈 Pick an upcoming CM above to see what the meta sheet recommends for it. The deck fill and Auto-pick then put its picks first.",
        "📈 Chọn một CM sắp tới ở trên để xem sheet meta gợi ý gì cho CM đó. Điền deck và Auto-pick sau đó sẽ ưu tiên các gợi ý ấy.",
    ),
    ("ⓘ community PvP sheet", "ⓘ sheet PvP cộng đồng"),
    (
        "{}\n{}\nRead {} by tools/update_knowledge.py --only meta.\n{}",
        "{}\n{}\nĐọc ngày {} bởi tools/update_knowledge.py --only meta.\n{}",
    ),
    (
        "What the community's PvP sheet recommends for this CM. ✨ Recommend whole deck (Step 4) puts its picks (★) first; in Step 5, \"Meta sheet\" sets how much they count for skills. Opinion, not game data{}.",
        "Những gì sheet PvP của cộng đồng gợi ý cho CM này. ✨ Gợi ý cả deck (Bước 4) ưu tiên các lựa chọn của sheet (★); ở Bước 5, \"Sheet meta\" quyết định mức ảnh hưởng của chúng với skill. Ý kiến cộng đồng, không phải dữ liệu game{}.",
    ),
    (
        "; the sheet says its advice past CM 21 still needs checking",
        "; sheet cho biết gợi ý sau CM 21 vẫn cần kiểm chứng",
    ),
    ("Best styles", "Style tốt nhất"),
    ("ⓘ why", "ⓘ vì sao"),
    ("Target stats", "Chỉ số mục tiêu"),
    (
        "\"++\" means more is better.",
        "\"++\" nghĩa là càng cao càng tốt.",
    ),
    ("Use these", "Dùng các số này"),
    (
        "Set Step 3's target stats to these",
        "Đặt chỉ số mục tiêu ở Bước 3 thành các số này",
    ),
    ("Trainees", "Trainee"),
    (
        "You own her. Rated {} by the sheet. Click to make her the trainee.",
        "Bạn sở hữu cô ấy. Sheet đánh giá {}. Bấm để chọn làm trainee.",
    ),
    (
        "Not in your roster. Rated {} by the sheet.",
        "Không có trong roster. Sheet đánh giá {}.",
    ),
    (
        "The sheet's decks and skill advice",
        "Deck và gợi ý skill của sheet",
    ),
    ("{} deck", "Deck {}"),
    ("any {}", "bất kỳ {}"),
    ("Borrowed from a friend", "Mượn từ bạn bè"),
    ("One of your five", "Một trong năm card của bạn"),
    ("Brought for: {}", "Mang theo cho: {}"),
    ("Needs LB {} or higher{}", "Cần LB {} trở lên{}"),
    ("You own it at LB {}", "Bạn sở hữu ở LB {}"),
    ("Not in your roster", "Không có trong roster"),
    ("Also good", "Cũng tốt"),
    ("Honorable mention", "Gợi ý thêm"),
    ("Honorable mention: {}", "Gợi ý thêm: {}"),
    (
        "Green: you own it. ↔: the borrowed friend card.",
        "Xanh lá: bạn sở hữu. ↔: card mượn từ bạn bè.",
    ),
    ("Acceleration", "Tăng tốc"),
    ("Parents", "Parent"),
    (
        "The advice names these umas' uniques, which a trainee inherits from parents: {}.",
        "Gợi ý có nhắc unique của các uma này, thứ trainee thừa hưởng từ parent: {}.",
    ),
    // Career → Plan: the deck.
    ("Step 4 · Deck", "Bước 4 · Deck"),
    (
        "five of your cards plus one borrowed from a friend; click a slot to change it",
        "năm card của bạn cộng một card mượn từ bạn bè; bấm vào một ô để đổi",
    ),
    ("✨ Recommend whole deck", "✨ Gợi ý cả deck"),
    (
        "The meta sheet's cards for this CM and style come first (★), strongest backing first; simulated careers rank the rest.",
        "Card của sheet meta cho CM và style này được ưu tiên (★), mức ủng hộ mạnh nhất trước; career mô phỏng xếp hạng phần còn lại.",
    ),
    (
        "Replace all six slots with the best fits for this goal and trainee. {}",
        "Thay cả sáu ô bằng những card phù hợp nhất với mục tiêu và trainee này. {}",
    ),
    ("Recommended", "Đã gợi ý"),
    ("✨ Fill empty slots", "✨ Điền ô trống"),
    (
        "Keep the cards you chose and fill the rest. {}",
        "Giữ các card bạn đã chọn và điền phần còn lại. {}",
    ),
    ("Filled", "Đã điền"),
    ("Friend", "Bạn bè"),
    ("Slot {}", "Ô {}"),
    (
        "Empty: click to borrow a friend's SSR card",
        "Trống: bấm để mượn một card SSR của bạn bè",
    ),
    (
        "Empty: click to choose one of your cards",
        "Trống: bấm để chọn một card của bạn",
    ),
    ("Score {} · {}", "Điểm {} · {}"),
    (
        "Working out why this card fits…",
        "Đang tính lý do card này phù hợp…",
    ),
    ("Click to change", "Bấm để đổi"),
    ("Remove", "Xóa"),
    (
        "⚠ {} is the trainee; her card can't be in the deck.",
        "⚠ {} là trainee; card của cô ấy không thể nằm trong deck.",
    ),
    (
        "⚠ Two {} cards; a deck holds only one card per character.",
        "⚠ Có hai card {}; deck chỉ giữ một card mỗi nhân vật.",
    ),
    ("✨ Why these cards", "✨ Vì sao chọn các card này"),
    (
        "simulated on the target course",
        "mô phỏng trên đường đua mục tiêu",
    ),
    (
        "estimated from how their conditions fit (🏁 Simulate skills below to measure them)",
        "ước tính từ độ phù hợp điều kiện (bấm 🏁 Mô phỏng skill bên dưới để đo)",
    ),
    (
        "Each card is scored by what it adds to a simulated {} career with the rest of the deck: stats toward the target stats (less once a stat passes its target), skill points, and the scenario link. Then the skills it can teach, {}, for this trainee's style and the course's distance, direction and slopes. Scores are stat-point equivalents. Suggestions from a model (knowledge/scenarios.json lists its assumptions), not a solved optimum.",
        "Mỗi card được chấm theo phần nó đóng góp cho career {} mô phỏng cùng phần còn lại của deck: chỉ số hướng tới chỉ số mục tiêu (giảm khi một chỉ số vượt mục tiêu), điểm skill và liên kết scenario. Sau đó là các skill card có thể dạy, {}, cho style của trainee và cự ly, hướng cua, độ dốc của đường đua. Điểm quy đổi theo điểm chỉ số. Đây là gợi ý từ mô hình (knowledge/scenarios.json liệt kê giả định), không phải phương án tối ưu tuyệt đối.",
    ),
    ("Scoring the cards…", "Đang chấm điểm các card…"),
    ("(friend)", "(bạn bè)"),
    (
        "Recommendation score before the repeat-type penalty",
        "Điểm gợi ý trước khi trừ hình phạt trùng loại card",
    ),
    ("Choose a friend card", "Chọn card bạn bè"),
    ("Choose a card", "Chọn card"),
    ("✖ Close", "✖ Đóng"),
    ("Leave empty", "Để trống"),
    (
        "Any Global SSR, at the LB set under the slot. Find someone lending it:",
        "Bất kỳ SSR trên Global, ở LB đặt dưới ô. Tìm người cho mượn:",
    ),
    (
        "uma.moe: a friend database to search for a support card to borrow",
        "uma.moe: cơ sở dữ liệu bạn bè để tìm support card mượn",
    ),
    (
        "ChronoGenesis: search trainers' showcased umas and MLB support cards",
        "ChronoGenesis: tìm uma trưng bày và support card MLB của trainer khác",
    ),
    ("🔍 Search uma or title", "🔍 Tìm uma hoặc tên card"),
    ("All", "Tất cả"),
    (
        "Scoring every card for this slot (simulated careers)…",
        "Đang chấm mọi card cho ô này (career mô phỏng)…",
    ),
    ("✨ RECOMMENDED FOR THIS SLOT", "✨ GỢI Ý CHO Ô NÀY"),
    ("#{} · score {}\n{} [{}]\n{}", "#{} · điểm {}\n{} [{}]\n{}"),
    ("ALL CARDS", "MỌI CARD"),
    (
        "This is the trainee's own card",
        "Đây là card của chính trainee",
    ),
    (
        "Another card of this character is already in the deck",
        "Đã có card khác của nhân vật này trong deck",
    ),
    (
        "\n#{} for this slot · score {}\n{}",
        "\n#{} cho ô này · điểm {}\n{}",
    ),
    (
        "Deck totals show here once you pick cards.",
        "Tổng deck sẽ hiện ở đây khi bạn chọn card.",
    ),
    (" · friend LB{} Lv{}", " · bạn bè LB{} Lv{}"),
    ("{} cards{}", "{} card"),
    (
        "DECK TOTALS AT THESE LEVELS  ⓘ",
        "TỔNG DECK Ở CÁC CẤP NÀY  ⓘ",
    ),
    (
        "Sums of each card's effect at its level. Data, not a simulation.",
        "Tổng hiệu ứng của từng card ở cấp hiện tại. Dữ liệu, không phải mô phỏng.",
    ),
    ("Stat bonus / initial:  {}", "Bonus chỉ số / ban đầu:  {}"),
    ("Friendship", "Friendship"),
    ("Training", "Huấn luyện"),
    ("Mood", "Tâm trạng"),
    ("Specialty", "Chuyên môn"),
    ("Race bonus", "Bonus race"),
    ("Hint freq.", "Tần suất hint"),
    ("Hint levels", "Cấp hint"),
    ("Initial bond", "Bond ban đầu"),
    ("Fail protect", "Chống fail"),
    ("Energy cost", "Chi phí energy"),
    ("Skill points", "Điểm skill"),
    ("Wit recovery", "Hồi Wit"),
    (
        "💡 Skill hints from the deck: {} fit · {} anywhere · {} wrong",
        "💡 Skill hint từ deck: {} phù hợp · {} dùng được mọi nơi · {} sai",
    ),
    ("✔ Fits this target", "✔ Phù hợp mục tiêu này"),
    ("◯ Works anywhere", "◯ Dùng được ở mọi nơi"),
    (
        "✖ Wrong style, distance or surface",
        "✖ Sai style, cự ly hoặc mặt sân",
    ),
    ("innate", "bẩm sinh"),
    ("her events", "event của cô ấy"),
    ("{} link (lyrics event)", "{} link (event lyrics)"),
    // Career → Plan: the career model and the deck-fill messages.
    (
        "Per career on average: {} trainings ({} with a friendship/rainbow card), {} races.",
        "Trung bình mỗi career: {} buổi huấn luyện ({} có card friendship/rainbow), {} race.",
    ),
    (" (assumed)", " (giả định)"),
    (
        "Linked card: +{} SP, +{} stats ({}, assumed)",
        "Card liên kết: +{} SP, +{} chỉ số ({}, giả định)",
    ),
    ("Training values: {}", "Giá trị huấn luyện: {}"),
    (
        "Assumed: great mood, rest below {} energy, {} optional races, objective races won {}% of the time, chain events {}%, random events {}%.",
        "Giả định: mood tốt nhất, nghỉ khi energy dưới {}, {} race tùy chọn, race mục tiêu thắng {}% số lần, chain event {}%, random event {}%.",
    ),
    (
        "Rules from knowledge/scenarios.json (updated {}). Log real careers with their final SP in Results to check the model.",
        "Quy tắc từ knowledge/scenarios.json (cập nhật {}). Ghi career thật cùng SP cuối ở Kết quả để kiểm tra mô hình.",
    ),
    (
        "{} {}: {} ★ from the meta sheet's picks for {}, {} from simulated {} careers. Hover a card to see why.",
        "{} {}: {} ★ từ lựa chọn của sheet meta cho {}, {} từ career {} mô phỏng. Rê chuột lên card để xem lý do.",
    ),
    (
        "{} {} from simulated {} careers. Hover a card to see why; they're suggestions from a model.",
        "{} {} từ career {} mô phỏng. Rê chuột lên card để xem lý do; đây là gợi ý từ mô hình.",
    ),
    (" within the {} SP budget", " trong ngân sách {} SP"),
    (
        ", {} of them ★ recommended by the meta sheet for {}",
        ", {} trong đó ★ được sheet meta gợi ý cho {}",
    ),
    (
        "; nothing this deck teaches is on the meta sheet's list for {}",
        "; không có skill nào deck này dạy nằm trong danh sách của sheet meta cho {}",
    ),
    ("Picked {} skill{}{}{}.", "Đã chọn {} skill{}{}{}."),
    (
        "left out (Umalator doesn't know them): {}",
        "bỏ qua (Umalator không biết): {}",
    ),
    (
        "picked the {} course; check the layout",
        "đã chọn đường đua {}; kiểm tra layout",
    ),
    (
        "{} isn't in Umalator; pick the course there",
        "{} không có trong Umalator; hãy chọn đường đua ở đó",
    ),
    (
        "the {}'s course and conditions are estimated, not announced yet",
        "đường đua và điều kiện của {} là ước tính, chưa được công bố",
    ),
    (
        "conditions the plan leaves open come from {} ({})",
        "điều kiện kế hoạch để trống lấy từ {} ({})",
    ),
    // Career → Plan: Step 5, skills to buy.
    ("Step 5 · Skills to buy", "Bước 5 · Skill cần mua"),
    (
        "pick a trainee and cards to see the skills on offer",
        "chọn trainee và card để xem các skill có thể mua",
    ),
    ("{} chosen", "{} đã chọn"),
    (
        "What the chosen skills cost after discounts, against the SP budget",
        "Chi phí các skill đã chọn sau giảm giá, so với ngân sách SP",
    ),
    ("✖ Clear", "✖ Xóa"),
    ("Unpick every skill", "Bỏ chọn mọi skill"),
    ("Stop auto-pick", "Dừng auto-pick"),
    (
        "Choose the skills to buy within the SP budget. It picks at once from single gains, then races the candidates to find the set that gains the most together: each step adds the skill whose measured gain on top of the skills already chosen is best per SP, then it tries swaps and checks the set in 1000 races.",
        "Chọn skill cần mua trong ngân sách SP. Trước tiên chọn ngay theo gain riêng, sau đó cho các ứng viên đua để tìm bộ cộng dồn tốt nhất: mỗi bước thêm skill có gain đo được trên nền các skill đã chọn tốt nhất mỗi SP, rồi thử đổi chỗ và kiểm tra bộ trong 1000 race.",
    ),
    ("🏁 Simulate skills", "🏁 Mô phỏng skill"),
    (
        "Race each skill alone on the plan's course, in realistic races, for the Gain alone column and the card rankings",
        "Cho từng skill riêng lẻ đua trên đường đua của kế hoạch, trong race thực tế, để có cột Gain riêng và xếp hạng card",
    ),
    ("Stop simulating", "Dừng mô phỏng"),
    ("Aim", "Nhắm tới"),
    ("Meta sheet", "Sheet meta"),
    (
        "How much the community meta sheet's skill advice counts. Community opinion, not game data.",
        "Mức ảnh hưởng của gợi ý skill từ sheet meta cộng đồng. Ý kiến cộng đồng, không phải dữ liệu game.",
    ),
    ("Fast Learner (−10%)", "Fast Learner (−10%)"),
    (
        "The Fast Learner condition: every skill costs 10% of its base price less (uma.guide glossary)",
        "Điều kiện Fast Learner: mỗi skill giảm 10% giá gốc (từ điển uma.guide)",
    ),
    ("I'm at the skill shop now", "Tôi đang ở skill shop"),
    (
        "Use the career's real final stats and SP, and only the skills on offer with their hint levels",
        "Dùng chỉ số cuối và SP thật của career, chỉ những skill đang bán cùng cấp hint của chúng",
    ),
    ("Hide skills that don't fit", "Ẩn skill không phù hợp"),
    ("{} skills · {} SP", "{} skill · {} SP"),
    ("{} L in {} races", "{} L trong {} race"),
    (
        "The chosen set against the trainee with only her unique, in realistic races (wit checks and rushing on). Simulator output.",
        "Bộ skill đã chọn so với trainee chỉ có unique, trong race thực tế (bật kiểm tra Wit và rushing). Kết quả trình mô phỏng.",
    ),
    ("(95%: {} to {})", "(95%: {} đến {})"),
    (
        "their single gains add up to {} L",
        "tổng gain riêng của chúng là {} L",
    ),
    (
        "Each skill alone, added up. Skills overlap and fire in the same stretches, so together they gain less than the sum.",
        "Cộng gain của từng skill riêng lẻ. Các skill chồng lấn và kích hoạt cùng đoạn nên cộng lại sẽ ít hơn tổng.",
    ),
    (
        "Explain: how auto-pick chose",
        "Giải thích: cách auto-pick chọn",
    ),
    ("SP budget set by hand:", "Ngân sách SP đặt thủ công:"),
    (
        "SP budget ≈ {}: the mean of {} simulated {} careers with this deck (10–90%: {}–{}; {}).",
        "Ngân sách SP ≈ {}: trung bình của {} career {} mô phỏng với deck này (10–90%: {}–{}; {}).",
    ),
    (
        "No career simulation (knowledge/scenarios.json missing); set a budget by hand:",
        "Không có mô phỏng career (thiếu knowledge/scenarios.json); đặt ngân sách thủ công:",
    ),
    ("set by hand", "đặt thủ công"),
    ("At the skill shop", "Ở skill shop"),
    (
        "Enter the stats and SP the career ended with, then tick the skills on offer below and set their hint levels. Auto-pick then works on exactly those.",
        "Nhập chỉ số và SP khi career kết thúc, rồi tick các skill đang bán bên dưới và đặt cấp hint. Auto-pick sẽ chỉ làm việc trên đúng những skill đó.",
    ),
    ("📋 Paste the list", "📋 Dán danh sách"),
    (
        "Paste or type the skills on offer, one per line, with a hint level if any: \"Corner Adept ○ Lv3\"",
        "Dán hoặc gõ các skill đang bán, mỗi dòng một skill, kèm cấp hint nếu có: \"Corner Adept ○ Lv3\"",
    ),
    ("Untick all", "Bỏ chọn tất cả"),
    ("{} on offer", "{} đang bán"),
    (
        "One skill per line, e.g.\nCorner Adept ○ Lv3\nGroundwork 2",
        "Mỗi dòng một skill, vd.\nCorner Adept ○ Lv3\nGroundwork 2",
    ),
    ("Tick these", "Chọn các skill này"),
    (
        " {} line{} matched no skill.",
        " {} dòng{} không khớp skill nào.",
    ),
    (
        "Ticked {} skill{} as on offer.{}",
        "Đã chọn {} skill{} là đang bán.{}",
    ),
    (
        "You banned it (🚫): auto-pick never buys it.",
        "Bạn đã cấm (🚫): auto-pick không bao giờ mua skill này.",
    ),
    (
        "Not ticked as on offer at the shop.",
        "Chưa tick là đang bán ở shop.",
    ),
    (
        "Can't trigger on this course, by the simulator's check.",
        "Không thể kích hoạt trên đường đua này, theo bước kiểm tra của trình mô phỏng.",
    ),
    ("{} Pin it (📌) to buy it.", "{} Ghim (📌) để mua."),
    (
        "Only if a parent's spark passes it on (3–9% a time at 0 affinity, uma.guide). Pin it (📌) to count on it.",
        "Chỉ khi spark của parent truyền lại (3–9% mỗi lần ở 0 affinity, uma.guide). Ghim (📌) để tính đến nó.",
    ),
    (
        "The simulator doesn't have it (most are scenario skills). Pin it (📌) to buy it anyway.",
        "Trình mô phỏng không có skill này (phần lớn là skill scenario). Ghim (📌) để vẫn mua.",
    ),
    (
        "A debuff: it slows rivals, which one simulated uma can't show.",
        "Skill debuff: làm chậm đối thủ, điều một uma mô phỏng không thể hiện được.",
    ),
    (
        "It depends on where other umas are, which the simulator assumes always works out.",
        "Nó phụ thuộc vị trí của các uma khác, điều trình mô phỏng luôn giả định là thuận lợi.",
    ),
    ("{}'s spark{}", "spark của {}{}"),
    ("on offer at the shop", "đang bán ở shop"),
    (
        "Rating / parent needs each skill's evaluation points, which aren't in knowledge/ yet.",
        "Rating / parent cần điểm đánh giá của từng skill, hiện chưa có trong knowledge/.",
    ),
    (
        "No simulator data; run tools/update_knowledge.py --only umalator.",
        "Chưa có dữ liệu trình mô phỏng; hãy chạy tools/update_knowledge.py --only umalator.",
    ),
    (
        "Enter the final stats from the skill shop screen first.",
        "Hãy nhập chỉ số cuối từ màn hình skill shop trước.",
    ),
    (
        "Pick a course or Champions Meeting for the plan first.",
        "Hãy chọn đường đua hoặc Champions Meeting cho kế hoạch trước.",
    ),
    (
        "That course isn't in the simulator's data.",
        "Đường đua đó không có trong dữ liệu của trình mô phỏng.",
    ),
    ("Set an SP budget first.", "Hãy đặt ngân sách SP trước."),
    (
        "No skills to choose from: pick a trainee and cards, or tick what the shop offers.",
        "Không có skill để chọn: hãy chọn trainee và card, hoặc tick những gì shop bán.",
    ),
    (
        "Stopped. The quick pick stays.",
        "Đã dừng. Kết quả chọn nhanh vẫn giữ nguyên.",
    ),
    (
        "The plan changed while auto-pick ran; press ✨ Auto-pick again.",
        "Kế hoạch đã thay đổi trong khi auto-pick chạy; hãy bấm ✨ Auto-pick lần nữa.",
    ),
    (
        "Picked {} skill{} in {} s.",
        "Đã chọn {} skill{} trong {} s.",
    ),
    (
        "Nothing on offer gains enough on this course to be worth buying.",
        "Không skill nào đang bán tăng đủ trên đường đua này để đáng mua.",
    ),
    (
        " Pin skills from \"Not simulated\" below ({}) to spend it.",
        " Ghim skill từ mục \"Chưa mô phỏng\" bên dưới ({}) để dùng số SP này.",
    ),
    (
        " Nothing else on offer gains in simulation.",
        " Không skill nào khác đang bán tăng trong mô phỏng.",
    ),
    ("{} {} SP left.{}", "{} còn {} SP.{}"),
    (
        "Auto-pick stopped unexpectedly.",
        "Auto-pick dừng đột ngột.",
    ),
    (
        "Quick pick done. Now racing the skills to find the best set (about 20 seconds)…",
        "Đã chọn nhanh xong. Giờ cho các skill đua để tìm bộ tốt nhất (khoảng 20 giây)…",
    ),
    (
        " These come from single gains or estimates: {}",
        " Các kết quả này đến từ gain riêng hoặc ước tính: {}",
    ),
    (
        "Picked {} skill{} worth {} evaluation points for about {} SP (uma.guide's skill data; aptitude scaling of distance and style skills isn't modelled).",
        "Đã chọn {} skill{} trị giá {} điểm đánh giá với khoảng {} SP (dữ liệu skill của uma.guide; chưa mô hình hóa việc nhân aptitude cho skill cự ly và style).",
    ),
    ("Offer", "Bán"),
    ("Gain alone", "Gain riêng"),
    ("In this set", "Trong bộ này"),
    ("Cost", "Chi phí"),
    ("Triggers", "Kích hoạt"),
    ("Why", "Vì sao"),
    (
        "Bought: chosen skills first",
        "Đã mua: skill được chọn trước",
    ),
    (
        "📌 always buy · 🚫 never buy. Click to cycle.",
        "📌 luôn mua · 🚫 không bao giờ mua. Bấm để chuyển.",
    ),
    ("On offer at the shop", "Đang bán ở shop"),
    (
        "Its hint level at the shop: each level takes 10/20/30/35/40% off (uma.guide)",
        "Cấp hint ở shop: mỗi cấp giảm 10/20/30/35/40% (uma.guide)",
    ),
    (
        "Lengths it gains on its own on the plan's course, in realistic races (~ means an estimate). Simulator output.",
        "Số length skill tự tăng trên đường đua của kế hoạch, trong race thực tế (~ là ước tính). Kết quả trình mô phỏng.",
    ),
    (
        "What it adds to the chosen set: the set against the set without it. After auto-pick runs.",
        "Phần skill thêm vào bộ đã chọn: bộ có skill so với bộ không có skill đó. Sau khi auto-pick chạy.",
    ),
    (
        "SP after discounts, including the ○/white a ◎/gold needs",
        "SP sau giảm giá, gồm cả bản ○/white mà ◎/gold cần",
    ),
    ("Gain alone per 100 SP", "Gain riêng mỗi 100 SP"),
    (
        "How often it triggered in the 1000-race check",
        "Tần suất kích hoạt trong lần kiểm tra 1000 race",
    ),
    (
        "Why it was or wasn't bought",
        "Vì sao skill được mua hoặc không",
    ),
    (
        "Where the skill comes from: the trainee, a card, a parent's spark",
        "Nguồn của skill: trainee, card, spark của parent",
    ),
    ("Bought. Click to unpick.", "Đã mua. Bấm để bỏ chọn."),
    ("Click to buy", "Bấm để mua"),
    (
        "Pinned: auto-pick always buys it. Click to ban it instead.",
        "Đã ghim: auto-pick luôn mua. Bấm để cấm thay vào đó.",
    ),
    (
        "Banned: auto-pick never buys it. Click to clear.",
        "Đã cấm: auto-pick không bao giờ mua. Bấm để bỏ cấm.",
    ),
    (
        "Click to pin it (always buy); click again to ban it (never buy)",
        "Bấm để ghim (luôn mua); bấm lần nữa để cấm (không bao giờ mua)",
    ),
    ("One hint level lower", "Giảm một cấp hint"),
    (
        "The hint level the shop shows: each level takes 10% off (35% at Lv4, 40% at Lv5)",
        "Cấp hint shop hiển thị: mỗi cấp giảm 10% (35% ở Lv4, 40% ở Lv5)",
    ),
    ("One hint level higher", "Tăng một cấp hint"),
    ("the skill advice", "gợi ý skill"),
    ("a recommended card's note", "ghi chú của card được gợi ý"),
    (
        "a recommended gold's ○/white",
        "bản ○/white của gold được gợi ý",
    ),
    (
        "Recommended by the meta sheet ({}): {}. Community opinion, not game data.",
        "Được sheet meta gợi ý ({}): {}. Ý kiến cộng đồng, không phải dữ liệu game.",
    ),
    ("passive", "passive"),
    ("at gate", "tại gate"),
    (
        "{}: the simulator doesn't log it as triggering",
        "{}: trình mô phỏng không ghi nhận kích hoạt",
    ),
    ("{}\nFrom: {}", "{}\nTừ: {}"),
    (
        "Pinned (📌): always bought.",
        "Đã ghim (📌): luôn được mua.",
    ),
    (
        "Swapped in: the set gained {} L.",
        "Đổi vào: bộ skill tăng {} L.",
    ),
    (
        "Added at step {}: {} L on top of the skills before it{}.",
        "Thêm ở bước {}: {} L so với các skill trước đó{}.",
    ),
    (" (with {} first)", " (với {} trước)"),
    ("Chosen by you.", "Bạn tự chọn."),
    (
        "Chosen (quick pick, from single gains).",
        "Được chọn (chọn nhanh, từ gain riêng).",
    ),
    ("in simulation", "trong mô phỏng"),
    ("by estimate", "theo ước tính"),
    (
        "The meta sheet recommends it, but it's worth {} L for {} SP on this course {}.",
        "Sheet meta gợi ý skill này, nhưng nó chỉ đáng {} L với {} SP trên đường đua này {}.",
    ),
    (
        "Gains little on this course ({} L {}).",
        "Gain ít trên đường đua này ({} L {}).",
    ),
    (
        "Others gave more per SP once the set was chosen.",
        "Các skill khác cho nhiều hơn mỗi SP khi đã chọn bộ.",
    ),
    (
        "Not simulated ({}): debuffs and skills that depend on other umas",
        "Chưa mô phỏng ({}): debuff và skill phụ thuộc uma khác",
    ),
    (
        "One simulated uma can't value these, so auto-pick leaves them to you. Pin one to buy it.",
        "Một uma mô phỏng không định giá được các skill này, nên auto-pick để bạn tự quyết. Ghim một skill để mua nó.",
    ),
    (
        "Pin it: auto-pick always buys it",
        "Ghim: auto-pick luôn mua",
    ),
    (
        "The meta sheet: {}. Community opinion.",
        "Sheet meta: {}. Ý kiến cộng đồng.",
    ),
    (
        "{} {}: in the last spurt she runs about {}% slower than at A ({} m).",
        "{} {}: ở đoạn nước rút cuối cô ấy chạy chậm hơn khoảng {}% so với A ({} m).",
    ),
    (
        "{} {}: she accelerates about {}% slower than at A.",
        "{} {}: cô ấy tăng tốc chậm hơn khoảng {}% so với A.",
    ),
    (
        "{} {}: her Wit counts {}% less, so skills trigger less often and she rushes more.",
        "{} {}: Wit của cô ấy chỉ tính {}%, nên skill kích hoạt ít hơn và cô ấy bị rushes nhiều hơn.",
    ),
    ("⚠ Below B for this goal", "⚠ Dưới B cho mục tiêu này"),
    (
        "Pink sparks from parents can raise it ({}). ",
        "Spark hồng từ parent có thể nâng nó ({}). ",
    ),
    (
        "{}Or pick a trainee who fits better. From the race simulator's aptitude coefficients.",
        "{}Hoặc chọn trainee phù hợp hơn. Theo hệ số aptitude của trình mô phỏng đua.",
    ),
    // Career → Race sim: the plan's simulation.
    (
        "Simulated {} skills on {}.",
        "Đã mô phỏng {} skill trên {}.",
    ),
    (
        "The skill simulation stopped unexpectedly.",
        "Mô phỏng skill dừng đột ngột.",
    ),
    ("Save the plan first.", "Hãy lưu kế hoạch trước."),
    (
        "The plan file has no ## Simulation section.",
        "File kế hoạch không có mục ## Simulation.",
    ),
    ("Couldn't write {}: {}.", "Không ghi được {}: {}."),
    ("Wrote the results into {}.", "Đã ghi kết quả vào {}."),
    // Career → Plan: why a card was ranked where it was.
    ("no stats", "không có chỉ số"),
    ("career {} · SP {}", "career {} · SP {}"),
    (
        "Friendship {} · Training {}",
        "Friendship {} · Huấn luyện {}",
    ),
    (
        "skills ≈ {} L ({}; best: {} {} L)",
        "skill ≈ {} L ({}; tốt nhất: {} {} L)",
    ),
    ("estimated", "ước tính"),
    (" (+{} hint {} L)", " (+{} hint {} L)"),
    // Phase 6: Race sim, Results and charts.
    ("  {} recovers: {} at {} m", "  {} hồi phục: {} tại {} m"),
    (
        "  {}'s last spurt starts at {} m",
        "  spurt cuối của {} bắt đầu ở {} m",
    ),
    ("(this run)", "(lần này)"),
    (
        ", by {} L (≈ {} s) on average.",
        ", hơn {} L (≈ {} s) trung bình.",
    ),
    (", the final corner", ", góc cuối cùng"),
    (
        "95% interval for the average gap: {} to {} L (1 L = 2.5 m). Simulator output.",
        "Khoảng tin cậy 95% của khoảng cách trung bình: {} đến {} L (1 L = 2.5 m). Kết quả trình mô phỏng.",
    ),
    (
        "A Rust port of Moomoolator's engine (umalator.app, engine v2). It simulates the umas against a virtual pacemaker; order conditions count as met. The same seed gives the same results as the site.",
        "Bản port sang Rust của engine Moomoolator (umalator.app, engine v2). Trình này cho các uma đua với một pacemaker ảo; điều kiện thứ tự được tính là đã thỏa. Cùng seed cho cùng kết quả như trên trang web.",
    ),
    (
        "A formula instead of races: an instant, rougher stamina estimate.",
        "Dùng công thức thay cho đua: ước tính stamina tức thì, thô hơn.",
    ),
    ("A straight", "Một đường thẳng"),
    ("ALL GLOBAL SKILLS", "TẤT CẢ SKILL GLOBAL"),
    ("ALL GLOBAL TRAINEES", "TẤT CẢ TRAINEE GLOBAL"),
    ("Account", "Tài khoản"),
    (
        "Acts at the gate: a quicker start",
        "Kích hoạt ở cổng xuất phát: xuất phát nhanh hơn",
    ),
    (
        "Add each skill to Uma 1 in turn and measure how many lengths it gains on this course.",
        "Thêm lần lượt từng skill vào Uma 1 và đo số length nó tăng trên đường đua này.",
    ),
    ("Add to Uma 1", "Thêm vào Uma 1"),
    ("Add your first entry above.", "Thêm mục đầu tiên ở trên."),
    (
        "Added. Ask Claude to compare it with the plan and update insights.md.",
        "Đã thêm. Hãy nhờ Claude so sánh với kế hoạch và cập nhật insights.md.",
    ),
    ("Advanced options", "Tùy chọn nâng cao"),
    ("All Global skills", "Tất cả skill Global"),
    (
        "All charts share the course's distance axis. Speed and HP are the median race (the one whose gap is closest to the median).",
        "Mọi biểu đồ dùng chung trục cự ly của đường đua. Tốc độ và HP lấy từ race trung vị (race có khoảng cách gần trung vị nhất).",
    ),
    (
        "An instant estimate of Uma 1's HP needs on",
        "Ước tính nhanh nhu cầu HP của Uma 1 trên",
    ),
    ("Average gap", "Khoảng cách TB"),
    ("Back to the page you were on", "Quay lại trang bạn vừa xem"),
    ("Best for Uma 2", "Tốt nhất với Uma 2"),
    ("Both spurt", "Cả hai spurt"),
    (
        "Both umas see the same random events, so the gap shows the build difference",
        "Hai uma gặp cùng sự kiện ngẫu nhiên, nên khoảng cách thể hiện đúng khác biệt của build",
    ),
    ("Careers", "Career"),
    ("Champions Meeting", "Champions Meeting"),
    ("Claude's notes", "Ghi chú của Claude"),
    ("Click to remove", "Bấm để bỏ"),
    (
        "Compare this run's gaps with the current one",
        "So sánh khoảng cách của lần chạy này với lần hiện tại",
    ),
    (
        "Copied the summary as markdown.",
        "Đã sao chép tóm tắt dạng markdown.",
    ),
    (
        "Copy the setup and results as markdown, to paste into notes or a plan",
        "Sao chép thiết lập và kết quả dạng markdown, để dán vào ghi chú hoặc kế hoạch",
    ),
    (
        "Copy this build to Uma {}",
        "Sao chép build này sang Uma {}",
    ),
    ("Copy →", "Sao chép →"),
    ("Corner {}{} ({}–{} m)", "Góc {}{} ({}–{} m)"),
    ("Couldn't save {}", "Không lưu được {}"),
    ("Couldn't write: {}", "Không ghi được: {}"),
    ("Cumulative", "Tích lũy"),
    ("Downhill", "Xuống dốc"),
    (
        "Downhill mode saves about {} HP, so {} is needed",
        "Chế độ xuống dốc tiết kiệm khoảng {} HP, nên cần {}",
    ),
    ("Downhill saving", "Tiết kiệm khi xuống dốc"),
    (
        "Downhills: {} m; at this Wit, downhill mode is on {}% of the time on them.",
        "Đoạn dốc: {} m; với Wit này, chế độ xuống dốc bật {}% thời gian trên các đoạn đó.",
    ),
    ("Duel %", "Tỉ lệ đấu %"),
    ("Dueling", "Đấu tay đôi"),
    (
        "Each row is one skill: where along the course it activated across the races (darker, more often), its average start (the line) and how often it fired.",
        "Mỗi dòng là một skill: vị trí trên đường đua nơi nó kích hoạt qua các race (càng đậm càng thường xuyên), điểm bắt đầu trung bình (đường kẻ) và tần suất kích hoạt.",
    ),
    (
        "Each skill is added to Uma 1 in turn to see how much it helps on",
        "Lần lượt thêm từng skill vào Uma 1 để xem nó giúp ích bao nhiêu trên",
    ),
    ("Each uma", "Từng uma"),
    ("Earlier Champions Meetings…", "Champions Meeting trước đó…"),
    (
        "Earlier runs to compare against, each uma's numbers, and export",
        "Các lần chạy trước để so sánh, số liệu của từng uma và xuất dữ liệu",
    ),
    (
        "Enough for a full spurt, with {} HP to spare. Minimum Stamina for it: {}.",
        "Đủ cho full spurt, còn dư {} HP. Stamina tối thiểu để đạt: {}.",
    ),
    ("Entries ({})", "Mục ({})"),
    (
        "Entries are saved in the results folder, newest first. Claude reads them to check plans against what really happened.",
        "Các mục được lưu trong thư mục results, mới nhất trước. Claude đọc chúng để đối chiếu kế hoạch với những gì thực sự đã xảy ra.",
    ),
    (
        "Every race's gap at the finish. Right of zero, Uma 2 won.",
        "Khoảng cách mỗi race khi về đích. Bên phải số 0 là Uma 2 thắng.",
    ),
    ("Export", "Xuất dữ liệu"),
    ("Files", "Tệp"),
    ("Fill in more than the date.", "Hãy điền thêm ngoài ngày."),
    (
        "Fill in the Planner's trainee, target stats, skills, course and conditions",
        "Điền trainee, chỉ số mục tiêu, skill, đường đua và điều kiện từ Kế hoạch",
    ),
    (
        "Fill in what happened and press ＋ Add entry. The ✨ buttons suggest values from your roster and the open plan. Saved to {}.",
        "Điền những gì đã xảy ra rồi nhấn ＋ Thêm mục. Các nút ✨ gợi ý giá trị từ roster và kế hoạch đang mở. Lưu vào {}.",
    ),
    ("Final", "Cuối"),
    ("Final leg", "Chặng cuối"),
    ("Force a full spurt", "Ép full spurt"),
    (
        "Front runners fighting for the lead early on",
        "Các uma chạy trước tranh vị trí dẫn đầu ngay từ đầu",
    ),
    ("Full spurt", "Full spurt"),
    ("Gap per race", "Khoảng cách mỗi race"),
    ("Ground", "Mặt sân"),
    (
        "HP at the finish and what a full spurt needs",
        "HP khi về đích và full spurt cần những gì",
    ),
    ("HP calculator", "Máy tính HP"),
    ("HP left", "HP còn lại"),
    (
        "HP left at the finish, per race",
        "HP còn lại khi về đích, theo từng race",
    ),
    ("HP survival", "Sống sót (HP)"),
    (
        "HP: shaded, rushed; +, a recovery skill",
        "HP: vùng tô là rushed; dấu +, skill hồi phục",
    ),
    (
        "Her {} aptitude for this race, S (best) to G",
        "Aptitude {} của uma cho đua này, từ S (tốt nhất) đến G",
    ),
    (
        "Hints and events from cards you own, skills of umas you own, and Uma 1's own skills",
        "Hint và sự kiện từ card bạn sở hữu, skill của uma bạn sở hữu, và skill riêng của Uma 1",
    ),
    ("Histogram", "Biểu đồ cột"),
    (
        "How many races ended with each gap",
        "Có bao nhiêu race kết thúc ở mỗi khoảng cách",
    ),
    (
        "How many races to run. More is steadier but slower; 1000 is plenty.",
        "Số race cần chạy. Nhiều hơn thì ổn định hơn nhưng chậm hơn; 1000 là đủ.",
    ),
    ("In the main UmaYu folder", "Trong thư mục UmaYu chính"),
    (
        "Its conditions can't be met on this course",
        "Điều kiện của nó không thể thỏa trên đường đua này",
    ),
    ("Knowledge", "Kiến thức"),
    ("L / 100 SP", "L / 100 SP"),
    ("L, Uma 2's lead", "L, Uma 2 dẫn trước"),
    ("Lane movement", "Đổi làn"),
    ("Last spurt", "Spurt cuối"),
    (
        "Late-race duels on the final straight",
        "Đấu tay đôi cuối đường đua trên đường thẳng về đích",
    ),
    ("League of Heroes", "League of Heroes"),
    ("Left out: {}", "Đã bỏ qua: {}"),
    (
        "Level of her unique skill, 1–6",
        "Cấp skill unique của cô ấy, 1–6",
    ),
    ("Logs", "Sổ ghi"),
    (
        "Markdown notes in this folder. Click one to read it.",
        "Ghi chú markdown trong thư mục này. Bấm một file để đọc.",
    ),
    ("Max HP", "Max HP"),
    (
        "Max HP and what a full-speed race needs (HP calculator)",
        "HP tối đa và nhu cầu của một race full tốc độ (máy tính HP)",
    ),
    (
        "Max HP {}; a full spurt needs about {} ({} before the final leg, {} after).",
        "HP tối đa {}; full spurt cần khoảng {} ({} trước chặng cuối, {} sau đó).",
    ),
    ("Mean", "Trung bình"),
    ("Median", "Trung vị"),
    ("Middle", "Giữa"),
    ("Middle leg", "Chặng giữa"),
    ("Min Stamina", "Stamina tối thiểu"),
    ("Min Stamina (downhills)", "Stamina tối thiểu (có dốc)"),
    ("Min–max", "Min–max"),
    (
        "Moomoolator's closed-form estimate from Uma 1's Stamina, Guts, Wit and Speed. It ignores mood, aptitude and ground; confirm with ▶ Stamina.",
        "Ước tính công thức của Moomoolator từ Stamina, Guts, Wit và Speed của Uma 1. Bỏ qua tâm trạng, aptitude và mặt sân; hãy kiểm tra lại bằng ▶ Stamina.",
    ),
    ("Needed", "Cần"),
    ("Never activated", "Chưa từng kích hoạt"),
    (
        "Never activated in these races.",
        "Chưa từng kích hoạt trong các race này.",
    ),
    (
        "Never fired: failed Wit checks, or a rare condition",
        "Chưa kích hoạt: trượt kiểm tra Wit, hoặc điều kiện hiếm",
    ),
    (
        "Never fired: its condition didn't come up",
        "Chưa kích hoạt: điều kiện không xảy ra",
    ),
    ("New seed each run", "Seed mới mỗi lần chạy"),
    ("No outfit (no unique)", "Không có outfit (không có unique)"),
    (
        "No skills to test for this uma on this course.",
        "Không có skill nào để thử cho uma này trên đường đua này.",
    ),
    (
        "No table found in the file.",
        "Không tìm thấy bảng trong file.",
    ),
    (
        "No table found in this file.",
        "Không tìm thấy bảng trong file này.",
    ),
    ("Nothing logged yet", "Chưa ghi gì"),
    (
        "ON YOUR ACCOUNT (cards and umas you own)",
        "TRÊN TÀI KHOẢN CỦA BẠN (card và uma bạn sở hữu)",
    ),
    (
        "Off: rerun with the same seed for repeatable results",
        "Tắt: chạy lại với cùng seed để có kết quả lặp lại",
    ),
    (
        "One log per kind of result. Pick one to add to it or read it.",
        "Mỗi loại kết quả có một sổ. Chọn một sổ để thêm mục hoặc đọc.",
    ),
    (
        "Open it in your default program for .md files",
        "Mở bằng chương trình mặc định cho file .md",
    ),
    ("Opening", "Mở đầu"),
    (
        "Opening and middle legs {} + final leg and spurt {}",
        "Chặng đầu và giữa {} + chặng cuối và spurt {}",
    ),
    ("Opening leg", "Chặng mở đầu"),
    ("Overview", "Tổng quan"),
    (
        "Passive: on for the whole race while its condition holds",
        "Passive: có hiệu lực suốt đua khi điều kiện được thỏa",
    ),
    (
        "Pick a Champions Meeting on the left: the meta sheet recommends stats per CM.",
        "Chọn một Champions Meeting ở bên trái: sheet meta khuyến nghị chỉ số theo từng CM.",
    ),
    ("Pick a course first.", "Hãy chọn đường đua trước."),
    ("Pinned: {}", "Đã ghim: {}"),
    ("Plans", "Kế hoạch"),
    (
        "Press the button to run it in the background.",
        "Nhấn nút để chạy nền.",
    ),
    ("Race", "Đua"),
    (
        "Race Uma 1 against Uma 2 many times: who wins, by how much, and where.",
        "Cho Uma 1 đua với Uma 2 nhiều lần: ai thắng, thắng bao nhiêu và ở đâu.",
    ),
    ("Race setup", "Thiết lập đua"),
    ("Read the file again from disk", "Đọc lại file từ ổ đĩa"),
    ("Recent runs", "Các lần chạy gần đây"),
    (
        "Recovery skills (% of max HP)",
        "Skill hồi phục (% HP tối đa)",
    ),
    (
        "Remove every skill except the unique",
        "Bỏ mọi skill trừ unique",
    ),
    (
        "Run Uma 1 alone and see the HP she has left at the finish.",
        "Cho Uma 1 chạy một mình và xem HP còn lại khi về đích.",
    ),
    ("Runs", "Lần chạy"),
    (
        "Runs in the background on the last run's setup",
        "Chạy nền với thiết lập của lần chạy trước",
    ),
    ("SP", "SP"),
    (
        "Save the results shown on the tab you pick next (Overview, Race…) as a picture in Pictures\\UmaYu",
        "Lưu kết quả đang hiển thị ở tab bạn chọn tiếp theo (Tổng quan, Đua…) thành ảnh trong Pictures\\UmaYu",
    ),
    ("Saved at {}", "Lưu tại {}"),
    ("Saved {}", "Đã lưu {}"),
    ("Scrub through the race", "Kéo để tua race"),
    ("Season", "Mùa"),
    (
        "Set up Uma 1 and Uma 2 and press ▶ Run. The gap is Uma 2's lead over Uma 1 in lengths (1 L = 2.5 m).",
        "Thiết lập Uma 1 và Uma 2 rồi nhấn ▶ Chạy. Khoảng cách là số length Uma 2 dẫn trước Uma 1 (1 L = 2.5 m).",
    ),
    (
        "Short of a full spurt: needs {} Stamina, or recovery skills worth {}% of max HP.",
        "Chưa đủ full spurt: cần {} Stamina, hoặc skill hồi phục tương đương {}% HP tối đa.",
    ),
    (
        "Shows how far short of a full spurt the build is",
        "Cho thấy build còn thiếu bao nhiêu so với full spurt",
    ),
    ("Skills ({})", "Skill ({})"),
    (
        "Skills can fail to activate on a Wit roll",
        "Skill có thể không kích hoạt khi roll Wit",
    ),
    ("Skills on your account", "Skill trên tài khoản của bạn"),
    (
        "Sort by lengths per 100 SP",
        "Sắp xếp theo length trên 100 SP",
    ),
    ("Sparks", "Spark"),
    (
        "Speed (m/s): bars above are skills firing; dashes, the last spurt; ✕, HP ran out",
        "Tốc độ (m/s): thanh phía trên là skill kích hoạt; nét đứt là spurt cuối; ✕ là hết HP",
    ),
    ("Speed and HP, median run", "Tốc độ và HP, race trung vị"),
    ("Spot struggle", "Tranh vị trí"),
    ("Spurt", "Spurt"),
    (
        "Start the simulation. It runs in the background; you can keep using the app.",
        "Bắt đầu mô phỏng. Mô phỏng chạy nền, bạn vẫn dùng app bình thường.",
    ),
    ("Stat templates", "Mẫu chỉ số"),
    ("Stop", "Dừng"),
    ("Stop the run", "Dừng lần chạy này"),
    ("Style apt.", "Apt. phong cách"),
    ("Surplus", "Dư"),
    ("Swap Uma 1 and Uma 2", "Đổi chỗ Uma 1 và Uma 2"),
    ("Sync RNG", "Đồng bộ RNG"),
    ("THIS UMA'S SKILLS", "SKILL CỦA UMA NÀY"),
    ("Team Trials", "Team Trials"),
    ("Test", "Thử"),
    (
        "The HP calculator ignores mood, aptitude and ground; the races above don't.",
        "Máy tính HP bỏ qua tâm trạng, aptitude và mặt sân; các race phía trên thì không.",
    ),
    (
        "The community meta sheet's recommended stats for {}: {}. Community opinion, not game data.",
        "Chỉ số sheet meta cộng đồng khuyến nghị cho {}: {}. Ý kiến cộng đồng, không phải dữ liệu game.",
    ),
    (
        "The course, where the lengths are won, and speed and HP along the race",
        "Đường đua, length được thắng ở đâu, cùng tốc độ và HP suốt cuộc đua",
    ),
    (
        "The defaults match umalator.app. Leave them unless you know you want something else.",
        "Mặc định khớp với umalator.app. Cứ giữ nguyên trừ khi bạn muốn khác.",
    ),
    ("The final straight", "Đường thẳng cuối cùng"),
    (
        "The gap is within noise: treat the two builds as even, or run more races.",
        "Khoảng cách nằm trong sai số: coi hai build ngang nhau, hoặc chạy thêm race.",
    ),
    (
        "The last 10 runs this session. Pin one to draw its gaps as an outline on Overview's chart.",
        "10 lần chạy gần nhất trong phiên này. Ghim một lần để vẽ khoảng cách của nó thành viền trên biểu đồ Tổng quan.",
    ),
    ("The race", "Cuộc đua"),
    (
        "The share of races that ended below each gap",
        "Tỉ lệ race kết thúc dưới mỗi khoảng cách",
    ),
    (
        "The simulation stopped unexpectedly.",
        "Mô phỏng dừng đột ngột.",
    ),
    (
        "The simulator can't run this skill",
        "Trình mô phỏng không chạy được skill này",
    ),
    (
        "The starting point for the random numbers. The same seed gives the same results.",
        "Điểm khởi đầu của các số ngẫu nhiên. Cùng seed cho cùng kết quả.",
    ),
    ("Time", "Thời gian"),
    (
        "Took out {} skills that won't activate in the {}.",
        "Đã bỏ {} skill sẽ không kích hoạt trong {}.",
    ),
    ("Turned off in the {}", "Đã tắt trong {}"),
    (
        "Two umas race each other many times on",
        "Hai uma đua với nhau nhiều lần trên",
    ),
    ("Typical gap", "Khoảng cách điển hình"),
    ("Uma 1 ahead", "Uma 1 dẫn"),
    ("Uma 1 by {} L ({}%)", "Uma 1 hơn {} L ({}%)"),
    (
        "Uma 1 is the plan's trainee without her bought skills; Uma 2 has them.",
        "Uma 1 là trainee của kế hoạch chưa có skill đã mua; Uma 2 có các skill đó.",
    ),
    (
        "Uma 1 races alone to check her HP lasts on",
        "Uma 1 chạy một mình để kiểm tra HP có đủ trên",
    ),
    ("Uma 1 spurts", "Uma 1 spurt"),
    ("Uma 1 wins {}%", "Uma 1 thắng {}%"),
    (
        "Uma 2 against Uma 2 without each skill in turn, 200 races each: the lengths she'd lose without it.",
        "Uma 2 đua với chính mình khi thiếu lần lượt từng skill, mỗi lượt 200 race: số length cô ấy sẽ mất nếu thiếu skill đó.",
    ),
    ("Uma 2 ahead", "Uma 2 dẫn"),
    ("Uma 2 by {} L ({}%)", "Uma 2 hơn {} L ({}%)"),
    ("Uma 2 spurts", "Uma 2 spurt"),
    ("Uma 2 wins {}%", "Uma 2 thắng {}%"),
    (
        "Uma 2 with +50 in each stat in turn, 300 races each: the lengths each +50 gains.",
        "Uma 2 cộng lần lượt +50 vào từng chỉ số, mỗi lượt 300 race: số length mỗi +50 mang lại.",
    ),
    ("Uma 2's lead (L)", "Uma 2 dẫn trước (L)"),
    (
        "Uma 2's lead along the race: the line is the median race, the band holds 8 races in 10.",
        "Uma 2 dẫn trước dọc đường đua: đường là race trung vị, dải chứa 8 trên 10 race.",
    ),
    ("Uma 2's lead over Uma 1", "Uma 2 dẫn trước Uma 1"),
    ("Uma {}'s stats", "Chỉ số của Uma {}"),
    (
        "Umalator's default (1200 / 1200 / 800 / 400 / 400)",
        "Mặc định của Umalator (1200 / 1200 / 800 / 400 / 400)",
    ),
    (
        "Umas can get over-eager mid-race and burn HP, as in the game",
        "Uma có thể hăng quá giữa đường đua và tốn HP, như trong game",
    ),
    (
        "Umas move between lanes on corners and straights",
        "Uma đổi làn ở các góc cua và đường thẳng",
    ),
    ("Unique Lv", "Cấp unique"),
    ("Uphill", "Lên dốc"),
    (
        "Upper bound: the chart assumes the skill's conditions are met as modelled (order conditions always). Uniques and evolved skills are left out.",
        "Cận trên: biểu đồ giả định điều kiện của skill luôn thỏa như mô hình (điều kiện thứ tự luôn đúng). Skill unique và skill đã tiến hóa bị loại.",
    ),
    ("WHAT TO TEST", "NỘI DUNG CẦN THỬ"),
    (
        "Watch the median race: two dots run the course, and skills pop up as they fire",
        "Xem race trung vị: hai chấm chạy trên đường đua, skill hiện lên khi kích hoạt",
    ),
    ("Weather", "Thời tiết"),
    (
        "What each of Uma 2's skills is worth",
        "Mỗi skill của Uma 2 đáng giá bao nhiêu",
    ),
    (
        "Where Uma 2's next training points matter",
        "Điểm huấn luyện tiếp theo của Uma 2 quan trọng ở đâu",
    ),
    ("Where each skill fired", "Skill kích hoạt ở đâu"),
    (
        "Where each skill fired, what each is worth, and where training points matter",
        "Skill kích hoạt ở đâu, mỗi skill đáng giá bao nhiêu và điểm huấn luyện quan trọng ở đâu",
    ),
    ("Where the lengths are won", "Length được thắng ở đâu"),
    (
        "Who wins, by how much, and how the gaps spread",
        "Ai thắng, thắng bao nhiêu và khoảng cách trải ra thế nào",
    ),
    ("With downhills", "Có dốc"),
    ("Worst for Uma 2", "Tệ nhất với Uma 2"),
    (
        "Writes these results into the plan's ## Simulation section",
        "Ghi kết quả này vào mục ## Simulation của kế hoạch",
    ),
    ("YOUR UMAS", "UMA CỦA BẠN"),
    (
        "Your plan's targets ({})",
        "Chỉ số mục tiêu của kế hoạch ({})",
    ),
    ("\nPinned run: {} runs here", "\nLần đã ghim: {} race ở đây"),
    ("\nScenario: {}", "\nKịch bản: {}"),
    (
        "\n{} skills won't activate; picking it drops them from both builds.",
        "\n{} skill sẽ không kích hoạt; chọn nó sẽ bỏ chúng khỏi cả hai build.",
    ),
    ("announced", "đã công bố"),
    ("finished with HP left {}%", "về đích còn {}% HP"),
    ("from Stamina", "từ Stamina"),
    ("largest gap", "khoảng cách lớn nhất"),
    ("left", "trái"),
    ("max", "tối đa"),
    ("mean", "trung bình"),
    ("median", "trung vị"),
    (
        "median HP saved on slopes",
        "trung vị HP tiết kiệm trên dốc",
    ),
    ("median of {} runs", "trung vị của {} race"),
    (
        "median; below 0 means she ran dry",
        "trung vị; dưới 0 nghĩa là đã cạn HP",
    ),
    ("needs", "cần"),
    ("no (+{}% heal)", "không (+{}% hồi)"),
    ("no outfit", "không có outfit"),
    (
        "of runs at top speed to the end",
        "số race chạy hết tốc độ tới đích",
    ),
    ("of runs finished with HP left", "số race về đích còn HP"),
    ("pinned run (outline)", "lần chạy đã ghim (viền)"),
    ("rate", "tỉ lệ"),
    ("right", "phải"),
    ("runs", "race"),
    ("share", "tỉ lệ"),
    ("smallest gap", "khoảng cách nhỏ nhất"),
    ("straight", "thẳng"),
    (
        "the simulator applies it without logging it as firing.",
        "trình mô phỏng áp dụng mà không ghi nhận là đã kích hoạt.",
    ),
    ("yes", "có"),
    ("{} ({}–{} m)", "{} ({}–{} m)"),
    (
        "{} m: {} by {} L (median)\nIn 8 of 10 races: {} to {} L",
        "{} m: {}, {} L (trung vị)\nTrong 8 trên 10 race: {} đến {} L",
    ),
    ("{} runs", "{} race"),
    (
        "{} to {} L: {} runs\n{}% of runs end below {} L",
        "{} đến {} L: {} race\n{}% số race kết thúc dưới {} L",
    ),
    (
        "{} vs {} · {} · {} · {} races",
        "{} vs {} · {} · {} · {} race",
    ),
    ("{} wins {}% of {} races", "{} thắng {}% trong {} race"),
    ("{} {}% ({}–{} m)", "{} {}% ({}–{} m)"),
    (
        "{}\nActivated in {}% of races, on average at {} m.\nMost often {}–{} m.",
        "{}\nKích hoạt trong {}% race, trung bình ở {} m.\nThường nhất ở {}–{} m.",
    ),
    ("{}–{} {}: {} runs", "{}–{} {}: {} race"),
    ("← Back", "← Quay lại"),
    ("← Copy", "← Sao chép"),
    ("↗ Open in editor", "↗ Mở bằng trình soạn thảo"),
    ("↻ Run again", "↻ Chạy lại"),
    ("⇄ Swap", "⇄ Đổi chỗ"),
    ("⏸ Pause", "⏸ Tạm dừng"),
    ("▶ Replay", "▶ Xem lại"),
    ("▶ Resume", "▶ Tiếp tục"),
    ("▶ Run", "▶ Chạy"),
    (
        "▶ Run simulates Uma 1 alone and reports the HP she has left at the finish.",
        "▶ Chạy sẽ mô phỏng Uma 1 một mình và báo HP còn lại khi về đích.",
    ),
    (
        "▶ Run tests every skill on Uma 1, two rounds like Moomoolator (25 runs, then 175 more for skills that gain). Wit checks, rushing and lane movement are off so each skill's own effect shows.",
        "▶ Chạy sẽ thử mọi skill trên Uma 1, hai vòng như Moomoolator (25 race, rồi thêm 175 race cho skill có gain). Kiểm tra Wit, rushing và đổi làn đều tắt để thấy đúng hiệu ứng riêng của từng skill.",
    ),
    ("⚖ Compare", "⚖ So sánh"),
    ("⚡ Quick", "⚡ Nhanh"),
    ("✨ pick", "✨ chọn"),
    ("＋ Add entry", "＋ Thêm mục"),
    ("＋ Add skill…", "＋ Thêm skill…"),
    ("＋ New entry", "＋ Mục mới"),
    ("＋ add", "＋ thêm"),
    ("🏁 Race sim", "🏁 Mô phỏng đua"),
    ("💾 Save to plan", "💾 Lưu vào kế hoạch"),
    ("📈 Use meta stats", "📈 Dùng chỉ số meta"),
    ("📊 Skills", "📊 Skill"),
    ("📋 Copy summary", "📋 Sao chép tóm tắt"),
    ("📋 Fill from the open plan", "📋 Điền từ kế hoạch đang mở"),
    ("📋 Load from Planner", "📋 Tải từ Kế hoạch"),
    ("📌 Pin", "📌 Ghim"),
    ("📌 Pinned", "📌 Đã ghim"),
    ("🔄 Reload", "🔄 Tải lại"),
    ("🖼 Save chart as PNG", "🖼 Lưu biểu đồ thành PNG"),
    ("First into the late race", "Vào chặng cuối đầu tiên"),
    ("Finish (game clock)", "Về đích (đồng hồ game)"),
    ("HP runs out (when it does)", "HP cạn (khi xảy ra)"),
    ("Last spurt starts", "Spurt cuối bắt đầu"),
    ("Spurt speed lost when short", "Tốc độ spurt mất khi thiếu"),
    ("Start delay", "Trễ xuất phát"),
    ("Date", "Ngày"),
    ("Purpose", "Mục đích"),
    ("Deck (LB)", "Deck (LB)"),
    (
        "Speed / Stamina / Power / Guts / Wit",
        "Speed / Stamina / Power / Guts / Wit",
    ),
    ("Final aptitudes", "Aptitude cuối"),
    ("Key skills", "Skill chính"),
    ("Total SP (spent + left)", "Tổng SP (đã tiêu + còn lại)"),
    ("Rank / score", "Hạng / điểm"),
    ("Cup", "Cup"),
    ("Team", "Đội"),
    ("Round", "Vòng"),
    ("Wins / races", "Thắng / race"),
    ("Date / season", "Ngày / mùa"),
    ("League / rank", "Giải / hạng"),
    ("Target sparks", "Spark mục tiêu"),
    ("Blue", "Xanh dương"),
    ("Pink", "Hồng"),
    ("Green", "Xanh lá"),
    ("White", "Trắng"),
    ("Parents used", "Parent đã dùng"),
    ("Final stats", "Chỉ số cuối"),
    ("Hit?", "Trúng?"),
    ("Date / week", "Ngày / tuần"),
    ("Class", "Hạng"),
    ("Umas on the team", "Uma trong đội"),
    ("Placings", "Thứ hạng"),
    ("Score", "Điểm"),
    ("Opponent strength", "Sức mạnh đối thủ"),
    // Phase 7: Ask, setup and profiles.
    (
        "Waiting for your answer on the card above.",
        "Đang chờ bạn trả lời trên thẻ ở trên.",
    ),
    ("Thinking…", "Đang suy nghĩ…"),
    ("Done: {}", "Xong: {}"),
    ("Looking up: {}", "Đang tra: {}"),
    ("Working…", "Đang xử lý…"),
    ("Preparing: {}", "Đang chuẩn bị: {}"),
    (
        "The model declined this request.",
        "Model đã từ chối yêu cầu này.",
    ),
    ("Declined: {}", "Bị từ chối: {}"),
    (
        "The answer hit the length limit and is cut off.",
        "Câu trả lời chạm giới hạn độ dài và bị cắt.",
    ),
    ("Answered by {} (fallback).", "Trả lời bởi {} (dự phòng)."),
    (
        "Its input was cut off or not valid JSON; the model was told to try again.",
        "Đầu vào của nó bị cắt hoặc không phải JSON hợp lệ; model đã được yêu cầu thử lại.",
    ),
    (
        "Stopped after many steps. Ask it to carry on, or ask something narrower.",
        "Đã dừng sau nhiều bước. Hãy bảo nó tiếp tục, hoặc hỏi phạm vi hẹp hơn.",
    ),
    ("Stopped.", "Đã dừng."),
    // Ask: the AI's response language (Settings → Appearance → Language).
    ("🌐 Response language: {}", "🌐 Ngôn ngữ trả lời: {}"),
    ("SHA-256:", "SHA-256:"),
    ("✔ Connected · {} models", "✔ Đã kết nối · {} model"),
    (
        "Follows Settings → Appearance → Language",
        "Theo Cài đặt → Giao diện → Ngôn ngữ",
    ),
    (
        "No API key. Set ANTHROPIC_API_KEY, enter one in ⚙ Settings → AI assistant, or log in with the ant CLI.",
        "Chưa có API key. Đặt ANTHROPIC_API_KEY, nhập key ở ⚙ Cài đặt → Trợ lý AI, hoặc đăng nhập bằng ant CLI.",
    ),
    ("The API reported an error.", "API báo lỗi."),
    ("API error: {}", "API báo lỗi: {}"),
    ("API error {}: {}", "API báo lỗi {}: {}"),
    ("unknown error", "lỗi không rõ"),
    ("curl failed: {}", "curl lỗi: {}"),
    ("no output from curl", "curl không trả về gì"),
    (
        "OpenCode isn't installed: tools/opencode/opencode.exe is missing.",
        "OpenCode chưa được cài: thiếu tools/opencode/opencode.exe.",
    ),
    ("The assistant saved '{}'", "Trợ lý đã lưu '{}'"),
    ("{} (allowed in Settings)", "{} (đã cho phép trong Cài đặt)"),
    ("no trainee yet", "chưa có trainee"),
    (
        "{} · {} · {} cards · {} skills",
        "{} · {} · {} card · {} skill",
    ),
    ("The assistant's working plan", "Kế hoạch nháp của trợ lý"),
    ("OpenCode isn't installed yet", "OpenCode chưa được cài"),
    (
        "It answers your questions for free, with no key and no account, and it is what runs a local Ollama model with UmaYu's own tools.",
        "Nó trả lời câu hỏi miễn phí, không cần key hay tài khoản, và cũng chính là thứ chạy model Ollama cục bộ với tool của UmaYu.",
    ),
    ("Downloading… {} / {} MB", "Đang tải… {} / {} MB"),
    // The Ask tab: OpenCode's download source and integrity card.
    (
        "📦 Download source & integrity",
        "📦 Nguồn tải & tính toàn vẹn",
    ),
    (
        "OpenCode CLI {} — the open-source runner behind opencode.ai, from github.com/{}. UmaYu uses it for the free OpenCode models and for local Ollama models.",
        "OpenCode CLI {} — trình chạy mã nguồn mở đứng sau opencode.ai, từ github.com/{}. UmaYu dùng nó cho model miễn phí của OpenCode và cho model Ollama cục bộ.",
    ),
    ("Release page:", "Trang phát hành:"),
    ("Installs to:", "Cài vào:"),
    ("Copy the full hash", "Sao chép toàn bộ hash"),
    (
        "The download is checked against this hash and size before opencode.exe is written: a mismatch installs nothing.",
        "Bản tải được đối chiếu hash và kích thước này trước khi ghi opencode.exe: lệch là không cài gì cả.",
    ),
    ("🔄 Check again", "🔄 Kiểm tra lại"),
    (
        "For an opencode.exe you downloaded from GitHub yourself, into tools\\opencode or onto PATH.",
        "Dành cho opencode.exe bạn tự tải từ GitHub, đặt vào tools\\\\opencode hoặc trên PATH.",
    ),
    (
        "Still no opencode.exe in tools\\opencode or on PATH.",
        "Vẫn không thấy opencode.exe trong tools\\\\opencode hay trên PATH.",
    ),
    // The Ask tab: Ollama probes that fail.
    (
        "couldn't run curl.exe, so Ollama can't be reached: {}",
        "Không chạy được curl.exe, nên không tới được Ollama: {}",
    ),
    (
        "Ollama isn't running on this server URL",
        "Ollama không chạy ở địa chỉ máy chủ này",
    ),
    (
        "Ollama sent something that isn't JSON: {}",
        "Ollama trả về thứ không phải JSON: {}",
    ),
    ("⬇ Download OpenCode ({} MB)", "⬇ Tải OpenCode ({} MB)"),
    (
        "OpenCode is installed. Ask away.",
        "Đã cài OpenCode. Hỏi thoải mái.",
    ),
    (
        "Couldn't list OpenCode models: {}",
        "Không liệt kê được model OpenCode: {}",
    ),
    ("OpenCode: {}", "OpenCode: {}"),
    (
        "OpenCode finished without an answer. Try again or pick another model.",
        "OpenCode kết thúc mà không có câu trả lời. Hãy thử lại hoặc chọn model khác.",
    ),
    ("Not answered in time.", "Không được trả lời kịp."),
    (
        "Ask about your account, or ask it to plan and simulate a career…  (Enter to send, Shift+Enter for a new line)",
        "Hỏi về tài khoản của bạn, hoặc bảo nó lập kế hoạch và mô phỏng một career…  (Enter để gửi, Shift+Enter để xuống dòng)",
    ),
    ("■ Stop", "■ Dừng"),
    (
        "Stop the answer and any simulation it started",
        "Dừng câu trả lời và mọi mô phỏng nó đã bắt đầu",
    ),
    ("Send ➤", "Gửi ➤"),
    ("💬 Ask", "💬 Hỏi đáp"),
    (
        "Ask in plain English, like you'd ask a friend who knows the game. It answers from your roster and the game data, and can plan and simulate careers for you.",
        "Hỏi bằng ngôn ngữ tự nhiên, như hỏi một người bạn hiểu game. Nó trả lời từ roster và dữ liệu game của bạn, đồng thời có thể lập kế hoạch và mô phỏng career giúp bạn.",
    ),
    ("What do you want to know?", "Bạn muốn biết gì?"),
    (
        "A free model (via OpenCode)",
        "Model miễn phí (qua OpenCode)",
    ),
    (
        "{} looks things up in your roster, the uma.guide data, your plans and results, labels what is data and what is opinion, and can build a plan and race it in the simulator. You can undo every change it makes.",
        "{} tra cứu roster, dữ liệu uma.guide, kế hoạch và kết quả của bạn, ghi rõ đâu là dữ liệu đâu là ý kiến, đồng thời có thể lập kế hoạch và cho đua trong trình mô phỏng. Bạn có thể hoàn tác mọi thay đổi nó thực hiện.",
    ),
    ("Try one of these:", "Thử một trong các câu sau:"),
    (
        "Plan the next Champions Meeting for my best Pace uma and simulate it.",
        "Lập kế hoạch Champions Meeting tiếp theo cho uma Pace mạnh nhất của tôi và mô phỏng.",
    ),
    (
        "Build me a Speed-heavy deck from my MLB SSRs for a Medium Turf race.",
        "Dựng cho tôi một deck thiên Speed từ các SSR MLB của tôi cho race Medium Turf.",
    ),
    (
        "Which of my support cards give a hint for a corner recovery skill?",
        "Support card nào của tôi cho hint cho skill hồi phục ở góc cua?",
    ),
    (
        "Which of my umas should I raise to Potential 5 first, and why?",
        "Tôi nên nâng uma nào lên Potential 5 trước, và vì sao?",
    ),
    ("low", "thấp"),
    ("medium", "vừa"),
    ("high", "cao"),
    ("xhigh", "rất cao"),
    ("💭 {}", "💭 {}"),
    ("✔ Approve", "✔ Duyệt"),
    ("✖ Deny", "✖ Từ chối"),
    (
        "Settings → AI assistant can allow plan saves and result logs without asking.",
        "Cài đặt → Trợ lý AI có thể cho phép lưu kế hoạch và ghi kết quả mà không hỏi.",
    ),
    ("↶ Undo", "↶ Hoàn tác"),
    (
        "Put back the plan and Race sim as they were before this step (and every later step)",
        "Khôi phục kế hoạch và Mô phỏng đua về trạng thái trước bước này (và mọi bước sau)",
    ),
    ("{} (borrowed friend card)", "{} (card bạn mượn)"),
    ("+ friend", "+ bạn"),
    (
        "Uma 2's lead in every race, in lengths (simulation)",
        "Khoảng dẫn của Uma 2 trong từng race, tính bằng length (mô phỏng)",
    ),
    ("+{} more", "+{} nữa"),
    ("Approved: {}", "Đã duyệt: {}"),
    ("You declined.", "Bạn đã từ chối."),
    ("Answered by", "Trả lời bởi"),
    ("🆓 OpenCode · free model", "🆓 OpenCode · model miễn phí"),
    ("🔑 Claude API · your key", "🔑 Claude API · key của bạn"),
    (
        "OpenCode isn't installed yet: the download is in the chat area.",
        "OpenCode chưa được cài: phần tải xuống nằm trong khung chat.",
    ),
    (
        "⚙ Change model, key or permissions",
        "⚙ Đổi model, key hoặc quyền",
    ),
    ("Settings → AI assistant", "Cài đặt → Trợ lý AI"),
    ("What it can do", "Nó có thể làm gì"),
    (
        "📋 Draft plans, decks and skills: undo each from the chat",
        "📋 Nháp kế hoạch, deck và skill: hoàn tác từng thứ ngay trong chat",
    ),
    (
        "🏁 Run the race simulator: at most 4 runs a question unless you ask",
        "🏁 Chạy trình mô phỏng đua: tối đa 4 lần mỗi câu hỏi trừ khi bạn yêu cầu",
    ),
    (
        "💾 Save plans and log results: asks first",
        "💾 Lưu kế hoạch và ghi kết quả: hỏi trước",
    ),
    (
        "✏ Change your roster: always asks",
        "✏ Thay đổi roster: luôn hỏi",
    ),
    ("This conversation", "Cuộc trò chuyện này"),
    ("{} tokens in · {} out", "{} token vào · {} ra"),
    (
        "{} read from the prompt cache (cheaper)",
        "{} đọc từ cache prompt (rẻ hơn)",
    ),
    (
        "Free models cost nothing; the count is for interest.",
        "Model miễn phí không tốn phí; con số chỉ để tham khảo.",
    ),
    ("🗑 New conversation", "🗑 Cuộc trò chuyện mới"),
    ("Lookups ({})", "Tra cứu ({})"),
    ("Model", "Model"),
    ("Loading models…", "Đang tải model…"),
    ("🔄 Refresh models", "🔄 Làm mới model"),
    (
        "OpenCode (opencode.ai) reads your files (the roster digest, uma.guide data, plans and results) and uses UmaYu's own tools to draft plans and run the simulator. It can't edit files or run commands; plans and results it saves go through the approval cards. Free models are offered for a limited time and are weaker than Claude.",
        "OpenCode (opencode.ai) đọc file của bạn (digest roster, dữ liệu uma.guide, kế hoạch và kết quả) và dùng các tool riêng của UmaYu để nháp kế hoạch và chạy trình mô phỏng. Nó không thể sửa file hay chạy lệnh; kế hoạch và kết quả nó lưu đều đi qua thẻ duyệt. Model miễn phí được cung cấp trong thời gian giới hạn và yếu hơn Claude.",
    ),
    ("Effort", "Mức suy nghĩ"),
    (
        "Higher effort thinks longer and costs more.",
        "Mức cao hơn suy nghĩ lâu hơn và tốn phí hơn.",
    ),
    ("API key", "API key"),
    ("Remember on this PC", "Ghi nhớ trên máy này"),
    ("💾 Save key", "💾 Lưu key"),
    ("Key saved.", "Đã lưu key."),
    ("Couldn't save the key.", "Không lưu được key."),
    ("Forget saved key", "Quên key đã lưu"),
    (
        "Get a key at console.anthropic.com. It is encrypted with Windows DPAPI for this user and kept in Windows Credential Manager; UmaYu never writes it to a file.",
        "Lấy key tại console.anthropic.com. Key được mã hoá bằng Windows DPAPI cho riêng người dùng này và lưu trong Windows Credential Manager; UmaYu không bao giờ ghi key ra file.",
    ),
    // Settings: the Claude API key vault and its transport policy.
    (
        "🔐 Stored in Windows Credential Vault (DPAPI)",
        "🔐 Lưu trong Windows Credential Vault (DPAPI)",
    ),
    (
        "🔐 Moved to the Windows Credential Vault (DPAPI)",
        "🔐 Đã chuyển vào Windows Credential Vault (DPAPI)",
    ),
    (
        "🔒 From ANTHROPIC_API_KEY in the environment",
        "🔒 Lấy từ ANTHROPIC_API_KEY trong biến môi trường",
    ),
    ("✖ No key set yet", "✖ Chưa đặt key"),
    ("Key in the vault: {}", "Key trong vault: {}"),
    (
        "The vault refused the saved key: {}",
        "Vault từ chối key đã lưu: {}",
    ),
    (
        "Key saved to the Windows Credential Vault.",
        "Đã lưu key vào Windows Credential Vault.",
    ),
    ("Couldn't save the key: {}", "Không lưu được key: {}"),
    ("That isn't a usable key: {}", "Key không dùng được: {}"),
    ("Key removed from the vault.", "Đã xoá key khỏi vault."),
    ("🔌 Verify key & TLS", "🔌 Kiểm tra key & TLS"),
    (
        "Asks the API which models this key may use: it checks the key and the TLS connection without spending chat tokens.",
        "Hỏi API xem key này được dùng những model nào: kiểm tra cả key và kết nối TLS mà không tốn token trò chuyện.",
    ),
    ("🔒 Lock & clear session", "🔒 Khoá & xoá phiên"),
    (
        "Forget the key held in RAM and empty this conversation.",
        "Xoá key đang giữ trong RAM và làm trống cuộc trò chuyện này.",
    ),
    (
        "Key and conversation cleared.",
        "Đã xoá key và cuộc trò chuyện.",
    ),
    ("Connection security", "Bảo mật kết nối"),
    (
        "Check the certificate's revocation status (OCSP/CRL)",
        "Kiểm tra trạng thái thu hồi chứng chỉ (OCSP/CRL)",
    ),
    (
        "Refuses a certificate that has been revoked, and one whose revocation status cannot be checked.",
        "Từ chối chứng chỉ đã bị thu hồi, và cả chứng chỉ không kiểm tra được trạng thái thu hồi.",
    ),
    (
        "Direct TLS connection (bypass the Windows proxy)",
        "Kết nối TLS trực tiếp (bỏ qua proxy của Windows)",
    ),
    (
        "Connects straight to api.anthropic.com or generativelanguage.googleapis.com instead of through the system proxy. Turn it on when you do not trust what sits between this PC and the internet.",
        "Kết nối thẳng tới api.anthropic.com hoặc generativelanguage.googleapis.com thay vì qua proxy hệ thống. Bật khi bạn không tin thứ gì đó nằm giữa máy này và Internet.",
    ),
    ("Cipher suite: {}", "Bộ mã hoá: {}"),
    ("Connection: {}", "Kết nối: {}"),
    ("Direct", "Trực tiếp"),
    ("System proxy", "Proxy hệ thống"),
    ("Spending guard", "Giới hạn chi phí"),
    ("Session token cap:", "Giới hạn token mỗi phiên:"),
    (
        "Stops a runaway reply or tool loop before it drains the key's balance. Raising it, or starting a new conversation, resets the count.",
        "Chặn câu trả lời hoặc vòng lặp tool chạy hoang trước khi rút cạn số dư của key. Nâng giới hạn hoặc mở cuộc trò chuyện mới sẽ đặt lại bộ đếm.",
    ),
    (
        "Allow the ant CLI fallback for an OAuth token",
        "Cho phép dùng ant CLI để lấy token OAuth",
    ),
    (
        "UmaYu can run the Anthropic ant CLI to borrow its logged-in access token. Off by default: nothing else runs behind your back.",
        "UmaYu có thể chạy Anthropic ant CLI để mượn access token đã đăng nhập. Mặc định tắt: không có gì chạy sau lưng bạn.",
    ),
    (
        "No API key to verify. Save one first.",
        "Chưa có key để kiểm tra. Hãy lưu key trước.",
    ),
    (
        "Checking the key and the connection…",
        "Đang kiểm tra key và kết nối…",
    ),
    (
        "✔ Verified · {} · {} models available",
        "✔ Hợp lệ · {} · {} model khả dụng",
    ),
    ("✔ Verified · {}", "✔ Hợp lệ · {}"),
    ("✖ {} ({})", "✖ {} ({})"),
    ("the key was refused", "key bị từ chối"),
    // Settings → AI assistant: the Google Gemini API key backend.
    (
        "Gemini models run on Google's servers with your own API key; use is billed to that key.",
        "Model Gemini chạy trên máy chủ Google với API key của riêng bạn; chi phí tính vào key đó.",
    ),
    (
        "No Google API key. Enter one in ⚙ Settings → AI assistant.",
        "Chưa có Google API key. Nhập key trong ⚙ Cài đặt → Trợ lý AI.",
    ),
    (
        "Asks Gemini which models this key may use: it checks the key and the TLS connection without spending chat tokens.",
        "Hỏi Gemini xem key này được dùng những model nào: kiểm tra cả key và kết nối TLS mà không tốn token trò chuyện.",
    ),
    (
        "Get a key at aistudio.google.com. It is encrypted with Windows DPAPI for this user and kept in Windows Credential Manager; UmaYu never writes it to a file. Gemini requests send the key only in the x-goog-api-key header, never in the URL.",
        "Lấy key tại aistudio.google.com. Key được mã hoá bằng Windows DPAPI cho riêng người dùng này và lưu trong Windows Credential Manager; UmaYu không bao giờ ghi key ra file. Request Gemini chỉ gửi key trong header x-goog-api-key, không bao giờ trong URL.",
    ),
    (
        "Not a usable Gemini model id: {}",
        "Model ID Gemini không dùng được: {}",
    ),
    (
        "The model produced a malformed tool call.",
        "Model tạo ra lời gọi tool bị lỗi định dạng.",
    ),
    (
        "Blocked by the model's safety filter ({}).",
        "Bị bộ lọc an toàn của model chặn ({}).",
    ),
    ("Blocked: {}", "Bị chặn: {}"),
    (
        "Stopped at the {} token session cap. Raise the cap in Settings → AI assistant, or start a new conversation.",
        "Đã dừng ở giới hạn {} token mỗi phiên. Nâng giới hạn trong Cài đặt → Trợ lý AI, hoặc mở cuộc trò chuyện mới.",
    ),
    (
        "The API answered with a redirect, which UmaYu never follows.",
        "API trả về chuyển hướng, và UmaYu không bao giờ đi theo chuyển hướng.",
    ),
    (
        "couldn't read the API's stream: {}",
        "không đọc được luồng dữ liệu của API: {}",
    ),
    (
        "No API key. Set ANTHROPIC_API_KEY, enter one in ⚙ Settings → AI assistant, or log in with the ant CLI.",
        "Chưa có API key. Đặt ANTHROPIC_API_KEY, nhập key trong ⚙ Cài đặt → Trợ lý AI, hoặc đăng nhập bằng ant CLI (phải bật trong Cài đặt).",
    ),
    (
        "What the assistant may do without asking",
        "Trợ lý được làm gì mà không cần hỏi",
    ),
    (
        "Drafts (the working plan, the Race sim's builds) always change at once and can be undone from the chat. Writing files asks first, unless you allow it here.",
        "Bản nháp (kế hoạch đang làm, build trong Mô phỏng đua) luôn thay đổi ngay và có thể hoàn tác từ chat. Ghi file sẽ hỏi trước, trừ khi bạn cho phép ở đây.",
    ),
    (
        "Save plans to the plans folder",
        "Lưu kế hoạch vào thư mục plans",
    ),
    (
        "Add entries to the results logs",
        "Thêm mục vào sổ ghi kết quả",
    ),
    (
        "Change your roster (limit breaks, stars, potential)",
        "Thay đổi roster (limit break, sao, potential)",
    ),
    ("Roster changes always ask.", "Thay đổi roster luôn hỏi."),
    ("key entered below", "key nhập bên dưới"),
    ("saved key", "key đã lưu"),
    ("no key set yet", "chưa đặt key"),
    ("OpenCode stopped with an error", "OpenCode dừng với lỗi"),
    ("OpenCode reported an error", "OpenCode báo lỗi"),
    ("Download failed: {}", "Tải xuống thất bại: {}"),
    (
        "The download didn't match the published checksum ({} bytes, sha256 {}), so nothing was installed.",
        "Bản tải về không khớp checksum công bố ({} byte, sha256 {}), nên không cài gì cả.",
    ),
    ("couldn't create {}: {}", "không tạo được {}: {}"),
    (
        "couldn't start curl.exe: {}",
        "không khởi chạy được curl.exe: {}",
    ),
    (
        "opencode.exe not found in the download: {}",
        "không tìm thấy opencode.exe trong bản tải: {}",
    ),
    (
        "couldn't start OpenCode: {}",
        "không khởi chạy được OpenCode: {}",
    ),
    (
        "keeps nothing, not used for training",
        "không giữ gì, không dùng để huấn luyện",
    ),
    (
        "not used for training; kept 30 days",
        "không dùng để huấn luyện; giữ 30 ngày",
    ),
    (
        "may be used to improve the model; kept 30 days",
        "có thể được dùng để cải thiện model; giữ 30 ngày",
    ),
    (
        "may be used to improve the model",
        "có thể được dùng để cải thiện model",
    ),
    (
        "NVIDIA trial: use is logged",
        "Bản dùng thử NVIDIA: hoạt động dùng được ghi log",
    ),
    ("used to train Meta models", "dùng để huấn luyện model Meta"),
    ("no data policy listed", "chưa công bố chính sách dữ liệu"),
    ("your own provider", "provider của bạn"),
    ("My account", "Tài khoản của tôi"),
    ("UmaYu folder not found.", "Không tìm thấy thư mục UmaYu."),
    (
        "Loaded {}: {} umas and {} support cards.",
        "Đã tải {}: {} uma và {} support card.",
    ),
    (
        " What was here before is saved as profiles/backups/{}.",
        " Dữ liệu trước đó đã được lưu thành profiles/backups/{}.",
    ),
    ("No data for that uma.", "Không có dữ liệu cho uma đó."),
    ("No data for that card.", "Không có dữ liệu cho card đó."),
    ("Unknown card type.", "Loại card không xác định."),
    ("Nothing to undo.", "Không có gì để hoàn tác."),
    ("Undid {} change.", "Đã hoàn tác {} thay đổi."),
    ("Undid {} changes.", "Đã hoàn tác {} thay đổi."),
    ("Welcome", "Chào mừng"),
    ("Make it yours", "Cá nhân hóa"),
    ("Your umas", "Uma của bạn"),
    ("Your cards", "Card của bạn"),
    ("All set", "Hoàn tất"),
    ("✨ Set up", "✨ Thiết lập"),
    ("Skip for now", "Bỏ qua lúc này"),
    (
        "Look around first. ⚙ Settings → Profile → Set up my collection opens this again.",
        "Cứ xem quanh đã. ⚙ Cài đặt → Hồ sơ → Thiết lập bộ sưu tập của tôi sẽ mở lại màn này.",
    ),
    ("✖ Close", "✖ Đóng"),
    ("Back to the app", "Quay lại app"),
    (
        "{} umas · {} support cards added",
        "{} uma · {} support card đã thêm",
    ),
    ("Finish →", "Hoàn tất →"),
    ("Next: your umas →", "Tiếp: uma của bạn →"),
    ("Next: your support cards →", "Tiếp: support card của bạn →"),
    (
        "Undo the last change (Ctrl+Z)",
        "Hoàn tác thay đổi cuối (Ctrl+Z)",
    ),
    ("Welcome to UmaYu", "Chào mừng đến với UmaYu"),
    (
        "Your helper for Uma Musume: Pretty Derby (Global): it knows the umas and support cards you own, plans careers for Champions Meetings and more, picks decks and skills, and races builds in a built-in simulator.",
        "Trợ thủ của bạn cho Uma Musume: Pretty Derby (Global): nó biết uma và support card bạn sở hữu, lập kế hoạch career cho Champions Meeting và hơn thế, chọn deck và skill, đồng thời cho build đua trong trình mô phỏng tích hợp.",
    ),
    (
        "First, tell it what you own. Everything stays on this computer.",
        "Trước tiên, hãy cho nó biết bạn sở hữu gì. Mọi thứ đều ở lại trên máy này.",
    ),
    ("📥 Load a profile", "📥 Tải profile"),
    (
        "Someone saved your account as a .umalord.json file, or you have a backup. Load it and you're done.",
        "Ai đó đã lưu tài khoản của bạn thành file .umalord.json, hoặc bạn có bản sao lưu. Tải lên là xong.",
    ),
    ("✨ Set up from scratch", "✨ Thiết lập từ đầu"),
    (
        "Click the umas and support cards you own: one click each. A few minutes, and you can add more any time.",
        "Bấm vào uma và support card bạn sở hữu: mỗi thứ một lần bấm. Vài phút là xong, và bạn có thể thêm bất cứ lúc nào.",
    ),
    (
        "This app already has {} umas and {} cards ({}). Setting up from scratch adds to them; ⚙ Settings → Profile → Start over empties them first.",
        "App đã có {} uma và {} card ({}). Thiết lập từ đầu sẽ thêm vào; ⚙ Cài đặt → Hồ sơ → Bắt đầu lại sẽ làm trống trước.",
    ),
    ("What should we call you?", "Chúng tôi nên gọi bạn là gì?"),
    (
        "Your trainer name: Home greets you by it, and profiles you save carry it.",
        "Tên trainer của bạn: Trang chủ dùng tên này để chào, và profile bạn lưu cũng mang tên này.",
    ),
    ("Your trainer name", "Tên trainer của bạn"),
    (
        "Leave it empty to be called Trainer.",
        "Để trống để được gọi là Trainer.",
    ),
    ("How should it look?", "Giao diện trông thế nào?"),
    (
        "Try them: the app changes as you click. All of this is in ⚙ Settings later.",
        "Cứ thử: app đổi ngay khi bạn bấm. Tất cả đều có trong ⚙ Cài đặt sau này.",
    ),
    ("Background and Seiun Sky", "Nền và Seiun Sky"),
    ("🎵 How about music?", "🎵 Thêm âm nhạc thì sao?"),
    (
        "The optional Game audio plug-in plays music directly from your local game install, 100% offline. It is off by default.",
        "Plug-in Âm thanh game tùy chọn phát nhạc trực tiếp từ bản cài đặt game trên máy, hoàn toàn ngoại tuyến 100%. Tắt theo mặc định.",
    ),
    ("Enable the Game audio plug-in", "Bật plug-in Âm thanh game"),
    (
        "💡 You can choose your game folder later in ⚙ Settings → Game audio.",
        "💡 Bạn có thể chọn thư mục game sau trong ⚙ Cài đặt → Âm thanh game.",
    ),
    (
        "This replaces what's in the app now ({}: {} umas, {} cards). That's saved to profiles/backups first, so you can load it back.",
        "Thao tác này thay thế dữ liệu hiện có trong app ({}: {} uma, {} card). Dữ liệu cũ được lưu vào profiles/backups trước, nên bạn có thể tải lại.",
    ),
    ("📥 Load this profile", "📥 Tải profile này"),
    ("Pick another", "Chọn file khác"),
    ("Load a profile", "Tải profile"),
    (
        "A profile is one .umalord.json file with someone's umas, cards, parents, plans and results. Pick one below, drag the file onto this window, or paste where it is.",
        "Profile là một file .umalord.json chứa uma, card, parent, kế hoạch và kết quả của ai đó. Chọn một file bên dưới, kéo file vào cửa sổ này, hoặc dán đường dẫn.",
    ),
    (
        "No profiles in the profiles folder or in Downloads yet.",
        "Chưa có profile nào trong thư mục profiles hoặc Downloads.",
    ),
    ("Choose", "Chọn"),
    ("{} in {}", "{} trong {}"),
    (
        "…or paste the file's full path",
        "…hoặc dán đường dẫn đầy đủ của file",
    ),
    ("📂 Open the profiles folder", "📂 Mở thư mục profiles"),
    (
        "Put a .umalord.json file here and it shows up above",
        "Đặt file .umalord.json ở đây và nó sẽ hiện bên trên",
    ),
    ("🔄 Look again", "🔄 Tìm lại"),
    ("You're all set, {}!", "Xong rồi, {}!"),
    ("Support cards", "Support card"),
    (
        "{} at 5★ · {} at 4★ · {} at 3★",
        "{} ở 5★ · {} ở 4★ · {} ở 3★",
    ),
    ("{} SSR · {} SR", "{} SSR · {} SR"),
    ("fully limit broken (MLB)", "đã full limit break (MLB)"),
    ("Maxed SSRs by type", "SSR đã max theo loại"),
    (
        "🏆 Next Champions Meeting: {}",
        "🏆 Champions Meeting tiếp theo: {}",
    ),
    ("📋 Plan for it", "📋 Lập kế hoạch cho kỳ này"),
    ("Plan a career", "Lập kế hoạch career"),
    (
        "Pick a goal and a trainee; get a deck and skills to buy.",
        "Chọn mục tiêu và trainee; nhận deck và skill cần mua.",
    ),
    ("Explore your collection", "Khám phá bộ sưu tập"),
    (
        "Everything you own, with effects at your level.",
        "Mọi thứ bạn sở hữu, kèm hiệu ứng ở cấp của bạn.",
    ),
    ("Open Home", "Mở Trang chủ"),
    (
        "Your stable at a glance and what's coming up.",
        "Đội uma của bạn trong nháy mắt và những gì sắp tới.",
    ),
    ("📝 Change what I own", "📝 Đổi những gì tôi sở hữu"),
    (
        "{} support cards and {} umas are ready to plan with.",
        "{} support card và {} uma sẵn sàng để lập kế hoạch.",
    ),
    (
        "Add your support cards any time from Collection → ＋ Add cards.",
        "Bạn có thể thêm support card bất cứ lúc nào từ Bộ sưu tập → ＋ Thêm card.",
    ),
    (
        "Your strongest type is {}: {} maxed SSR{}.",
        "Loại mạnh nhất của bạn là {}: {} SSR đã max{}.",
    ),
    (
        "Your strongest types are {} and {}: {} maxed SSRs each.",
        "Các loại mạnh nhất của bạn là {} và {}: mỗi loại {} SSR đã max.",
    ),
    ("Start over?", "Bắt đầu lại?"),
    (
        "This empties the app: {}'s {} umas, {} cards, parents, saved plans, results and notes.",
        "Thao tác này làm trống app: {1} uma, {2} card, parent, kế hoạch đã lưu, kết quả và ghi chú của {0}.",
    ),
    (
        "They're saved to profiles/backups first, so ⚙ Settings → Profile → Load a profile can bring them back.",
        "Chúng được lưu vào profiles/backups trước, nên ⚙ Cài đặt → Hồ sơ → Tải profile có thể khôi phục.",
    ),
    ("⚠ Back up and start over", "⚠ Sao lưu và bắt đầu lại"),
    (
        "Saved the old account as profiles/backups/{}.",
        "Đã lưu tài khoản cũ thành profiles/backups/{}.",
    ),
    ("Which umas do you have?", "Bạn có những uma nào?"),
    (
        "Which support cards do you have?",
        "Bạn có những support card nào?",
    ),
    (
        "Click one to add it. Hover an added one to set its stars and potential right on the tile.",
        "Bấm một thẻ để thêm. Rê chuột lên thẻ đã thêm để đặt sao và potential ngay trên thẻ.",
    ),
    (
        "Click one to add it. Hover an added one and click a diamond to set its limit break.",
        "Bấm một thẻ để thêm. Rê chuột lên thẻ đã thêm và bấm viên kim cương để đặt limit break.",
    ),
    (
        "Ctrl-click or Shift-click picks several for a bulk change. Keys: type to search (Enter adds the first match), arrows move, Space adds or removes, 1–5 sets stars (Shift for potential) or 0–4 sets LB, Delete removes, Ctrl+Z undoes.",
        "Ctrl-click hoặc Shift-click để chọn nhiều mục cho thay đổi hàng loạt. Phím: gõ để tìm (Enter thêm kết quả đầu tiên), mũi tên để di chuyển, Space thêm hoặc bỏ, 1–5 đặt sao (Shift cho potential) hoặc 0–4 đặt LB, Delete để bỏ, Ctrl+Z hoàn tác.",
    ),
    ("🔍 Search name or outfit", "🔍 Tìm tên hoặc outfit"),
    ("🔍 Search uma or card title", "🔍 Tìm uma hoặc tên card"),
    ("Only mine", "Chỉ của tôi"),
    ("Newest first", "Mới nhất trước"),
    (
        "Recent releases first: new players own the recent banners",
        "Bản phát hành gần đây trước: người chơi mới thường có banner mới",
    ),
    ("R cards", "Card R"),
    (
        "R cards are rarely worth a deck slot, so they're hidden unless you have them",
        "Card R hiếm khi đáng một ô deck, nên bị ẩn trừ khi bạn sở hữu",
    ),
    ("New picks start as", "Lựa chọn mới bắt đầu ở"),
    (
        "Set this first, then one click adds each item with these values. Set it to MLB, click every maxed card, then set it back for the rest.",
        "Đặt mục này trước, rồi mỗi lần bấm sẽ thêm món với các giá trị này. Đặt MLB, bấm mọi card đã max, rồi đặt lại cho phần còn lại.",
    ),
    ("New cards start at LB{}{}", "Card mới bắt đầu ở LB{}{}"),
    (" (maxed, MLB)", " (đã max, MLB)"),
    ("📋 Paste a list", "📋 Dán danh sách"),
    (
        "Type or paste what you own, one per line, like \"Kitasan Black MLB\"",
        "Gõ hoặc dán những gì bạn sở hữu, mỗi dòng một mục, như \"Kitasan Black MLB\"",
    ),
    ("{} picked", "Đã chọn {}"),
    ("Set limit break", "Đặt limit break"),
    (
        "Set all {} to LB{} (adds any not owned)",
        "Đặt tất cả {} sang LB{} (thêm cả mục chưa sở hữu)",
    ),
    ("✖ Remove {}", "✖ Bỏ {}"),
    ("Removed {}.", "Đã bỏ {}."),
    ("Unpick them all (Esc)", "Bỏ chọn tất cả (Esc)"),
    ("Nothing matches", "Không có kết quả"),
    (
        "Clear the search or the filters above.",
        "Xóa tìm kiếm hoặc bộ lọc phía trên.",
    ),
    ("{} of {} owned", "Sở hữu {} trên {}"),
    ("＋ Add all {} at LB{}", "＋ Thêm tất cả {} ở LB{}"),
    (
        "Adds every card in this group you haven't added, at the brush's limit break. Ctrl+Z undoes it.",
        "Thêm mọi card trong nhóm bạn chưa thêm, ở limit break của cọ. Ctrl+Z hoàn tác.",
    ),
    ("Added {} cards at LB{}.", "Đã thêm {} card ở LB{}."),
    ("Set stars and potential…", "Đặt sao và potential…"),
    (
        "Click: details on the right · stars and P on the tile set them",
        "Bấm: xem chi tiết bên phải · sao và P trên thẻ để đặt",
    ),
    ("Click to add", "Bấm để thêm"),
    (
        "{} [{}]\n{}\nRight-click for more",
        "{} [{}]\n{}\nChuột phải để xem thêm",
    ),
    ("Set limit break and level…", "Đặt limit break và level…"),
    (
        "Click: details on the right · click a diamond on the tile to set the LB",
        "Bấm: xem chi tiết bên phải · bấm viên kim cương trên thẻ để đặt LB",
    ),
    (
        "{} {} [{}]\ncard {}\n{}\nRight-click for more",
        "{} {} [{}]\ncard {}\n{}\nChuột phải để xem thêm",
    ),
    ("adds {}★ P{}", "thêm {}★ P{}"),
    ("adds LB{}", "thêm LB{}"),
    ("Edit", "Sửa"),
    (
        "Each level unlocks more of her own skills. P5 is maxed.",
        "Mỗi cấp mở thêm skill riêng của cô ấy. P5 là max.",
    ),
    (
        "The diamonds under the card in the game. All four is maxed (MLB).",
        "Các viên kim cương dưới card trong game. Đủ bốn viên là max (MLB).",
    ),
    ("Level (up to {} at LB{})", "Level (tối đa {} ở LB{})"),
    ("✖ Remove", "✖ Bỏ"),
    ("🔍 Open details", "🔍 Mở chi tiết"),
    (
        "See it in Collection (closes setup)",
        "Xem trong Bộ sưu tập (đóng màn thiết lập)",
    ),
    ("✏ {}", "✏ {}"),
    ("＋ Add", "＋ Thêm"),
    (
        "One uma or card per line, like \"Kitasan Black MLB\", \"Super Creek SSR LB3\" or \"Oguri Cap Starlight Beat 5* P5\". Typos are fine. Check the matches below, fix any that are wrong, then add them.",
        "Mỗi dòng một uma hoặc card, như \"Kitasan Black MLB\", \"Super Creek SSR LB3\" hoặc \"Oguri Cap Starlight Beat 5* P5\". Gõ sai cũng được. Kiểm tra các kết quả khớp bên dưới, sửa mục nào sai rồi thêm.",
    ),
    ("You wrote", "Bạn gõ"),
    ("Matched to", "Khớp với"),
    ("Adds as", "Thêm dưới dạng"),
    ("Sure?", "Chắc chắn?"),
    ("No match: pick one", "Không khớp: chọn một"),
    ("Best guesses", "Gợi ý tốt nhất"),
    ("Every support card", "Mọi support card"),
    ("Every uma, then every card", "Mọi uma, rồi mọi card"),
    ("no match", "không khớp"),
    ("unsure: check it", "chưa chắc: kiểm tra lại"),
    ("＋ Add {} to my collection", "＋ Thêm {} vào bộ sưu tập"),
    (
        "Missing values come from \"New picks start as\". Ctrl+Z undoes the whole list.",
        "Giá trị thiếu lấy từ \"Lựa chọn mới bắt đầu ở\". Ctrl+Z hoàn tác cả danh sách.",
    ),
    (
        "Added or updated {} from your list.",
        "Đã thêm hoặc cập nhật {} từ danh sách của bạn.",
    ),
    ("1 plan", "1 kế hoạch"),
    ("{} plans", "{} kế hoạch"),
    (
        "{} umas · {} cards · {} · saved {}",
        "{} uma · {} card · {} · lưu {}",
    ),
    ("Couldn't read {}: {}", "Không đọc được {}: {}"),
    ("Couldn't create {}: {}", "Không tạo được {}: {}"),
    ("Couldn't write {}: {}", "Không ghi được {}: {}"),
    (
        "{} isn't a umaLord profile.",
        "{} không phải profile umaLord.",
    ),
    ("{} has no roster in it.", "{} không có roster."),
    ("Couldn't remove {}: {}", "Không xóa được {}: {}"),
    // Phase 8: live data, roster warnings, the career model, meta/tier notes and auto-pick.
    ("{} days", "{} ngày"),
    ("{} h {} min", "{} giờ {} phút"),
    ("{} min", "{} phút"),
    ("in {}", "trong {}"),
    ("{} ago", "{} trước"),
    ("just now", "vừa xong"),
    ("{} min ago", "{} phút trước"),
    ("{} h ago", "{} giờ trước"),
    ("{} days ago", "{} ngày trước"),
    (", last fetched {}", ", lấy lần cuối {}"),
    (
        "{}\n{}\nChecked {}. Settings → Data and updates refreshes it.",
        "{}\n{}\nĐã kiểm tra {}. Cài đặt → Dữ liệu và cập nhật để làm mới.",
    ),
    (
        "📅 Checking the Champions Meeting schedule…",
        "📅 Đang kiểm tra lịch Champions Meeting…",
    ),
    (
        "📅 CM schedule: updated {} (umamusume.com)",
        "📅 Lịch CM: cập nhật {} (umamusume.com)",
    ),
    (
        "📅 CM schedule offline: from {} (umamusume.com)",
        "📅 Lịch CM ngoại tuyến: từ {} (umamusume.com)",
    ),
    (
        "📅 CM schedule offline: using data from {}",
        "📅 Lịch CM ngoại tuyến: dùng dữ liệu từ {}",
    ),
    (
        "📅 CM schedule: using data from {}",
        "📅 Lịch CM: dùng dữ liệu từ {}",
    ),
    ("Not fetched yet.", "Chưa lấy dữ liệu."),
    (
        "Fetching the live schedule is off (Settings → Data and updates).",
        "Đã tắt việc lấy lịch trực tuyến (Cài đặt → Dữ liệu và cập nhật).",
    ),
    ("the bundled data", "dữ liệu đi kèm"),
    (
        "Champions Meeting schedule updated from umamusume.com and umalator.app.",
        "Đã cập nhật lịch Champions Meeting từ umamusume.com và umalator.app.",
    ),
    (
        "Updated from umamusume.com; umalator.app didn't answer, so its last presets stay.",
        "Đã cập nhật từ umamusume.com; umalator.app không trả lời nên giữ các preset cũ.",
    ),
    (
        "umamusume.com didn't answer ({}); updated Umalator's estimates only.",
        "umamusume.com không trả lời ({}); chỉ cập nhật ước tính của Umalator.",
    ),
    (
        "Couldn't reach umamusume.com or umalator.app; using what was saved before.",
        "Không kết nối được umamusume.com hoặc umalator.app; dùng dữ liệu đã lưu trước đó.",
    ),
    ("unexpected reply: {}", "phản hồi không mong đợi: {}"),
    ("the site answered with code {}", "trang web trả về mã {}"),
    ("couldn't run curl.exe: {}", "không chạy được curl.exe: {}"),
    ("no answer", "không có phản hồi"),
    ("couldn't find the app bundle", "không tìm thấy app bundle"),
    (
        "no event presets in the app bundle",
        "không có preset sự kiện trong app bundle",
    ),
    ("Announced on {}", "Đã công bố trên {}"),
    ("Estimated by {}", "Ước tính bởi {}"),
    (
        "Announced on {}: the dates, course and conditions are official.",
        "Đã công bố trên {}: ngày, đường đua và điều kiện là chính thức.",
    ),
    (
        "Estimated: {} guesses the date, course and conditions until the official announcement, which can change them.",
        "Ước tính: {} đoán ngày, đường đua và điều kiện cho đến khi có thông báo chính thức, và thông báo có thể thay đổi chúng.",
    ),
    ("the bundled Umalator data", "dữ liệu Umalator đi kèm"),
    ("UmaYu folder not found", "Không tìm thấy thư mục UmaYu"),
    (
        "{} (run: python -I -X utf8 tools/update_knowledge.py)",
        "{} (chạy: python -I -X utf8 tools/update_knowledge.py)",
    ),
    (
        "Community tier list{}: Team Trials {}{}, Champions Meeting {}{}. Why: {}.{} Source: {}, sheet updated {}. Community opinion.",
        "Tier list cộng đồng{}: Team Trials {}{}, Champions Meeting {}{}. Lý do: {}.{} Nguồn: {}, sheet cập nhật {}. Ý kiến cộng đồng.",
    ),
    (", filed under {}", ", xếp vào {}"),
    (
        " Team Trials points per SP: {}.",
        " Điểm Team Trials mỗi SP: {}.",
    ),
    ("no reason given", "không nêu lý do"),
    ("meta sheet {}: {}{}", "sheet meta {}: {}{}"),
    ("; counts {}% at your LB {}", "; tính {}% ở LB {} của bạn"),
    ("{} {} deck", "deck {} {}"),
    ("{} {} borrow", "mượn {} {}"),
    (
        "{} {} deck asks for any {} card",
        "deck {} {} cần bất kỳ card {} nào",
    ),
    ("honorable mention", "gợi ý thêm"),
    ("the ○/white of {}", "bản ○/white của {}"),
    ("Races", "Các race"),
    ("Events", "Sự kiện"),
    (
        "Card row with unreadable ID: {}",
        "Dòng card có ID không đọc được: {}",
    ),
    (
        "{} {}: ID doesn't encode a rarity",
        "{} {}: ID không chứa rarity",
    ),
    (
        "{} {}: unknown type '{}'",
        "{} {}: loại không xác định '{}'",
    ),
    (
        "{} {}: unreadable LB or level",
        "{} {}: không đọc được LB hoặc level",
    ),
    (
        "{} {}: Lv{} is above the {} cap of {} at LB{}",
        "{} {}: Lv{} vượt mức tối đa {} của {} ở LB{}",
    ),
    (
        "Uma row with unreadable ID: {}",
        "Dòng uma có ID không đọc được: {}",
    ),
    (
        "{} {}: unreadable stars or potential",
        "{} {}: không đọc được sao hoặc potential",
    ),
    (
        "{} {}: stars and potential must be 1–5",
        "{} {}: sao và potential phải từ 1–5",
    ),
    (
        "That ID doesn't encode a rarity.",
        "ID đó không chứa rarity.",
    ),
    (
        "Level must be 1–{} for {} at LB{}.",
        "Level phải từ 1–{} cho {} ở LB{}.",
    ),
    (
        "Couldn't find the card table's header.",
        "Không tìm thấy header của bảng card.",
    ),
    (
        "Couldn't find the card table under the rarity heading.",
        "Không tìm thấy bảng card dưới tiêu đề rarity.",
    ),
    (
        "Stars and potential run 1–5.",
        "Sao và potential chạy từ 1–5.",
    ),
    (
        "Couldn't find the uma table in account/umas.md.",
        "Không tìm thấy bảng uma trong account/umas.md.",
    ),
    ("Tie-break", "Phân định hòa"),
    ("Strong", "Mạnh"),
    (
        "Simulation only: the meta sheet's skill advice doesn't count.",
        "Chỉ mô phỏng: gợi ý skill của sheet meta không được tính.",
    ),
    (
        "The meta sheet's advice only decides between skills the simulation finds about equal (+0.05 L per unit of backing).",
        "Gợi ý của sheet meta chỉ phân định giữa các skill mà mô phỏng thấy gần bằng nhau (+0.05 L mỗi đơn vị ủng hộ).",
    ),
    (
        "The meta sheet's skills first, as long as they can trigger on the course (+2 L per unit of backing).",
        "Ưu tiên skill của sheet meta, miễn là chúng kích hoạt được trên đường đua (+2 L mỗi đơn vị ủng hộ).",
    ),
    ("Win the CM race (lengths)", "Thắng race CM (theo length)"),
    ("Team Trials (consistency)", "Team Trials (độ ổn định)"),
    ("Rating / parent (points)", "Rating / parent (điểm)"),
    (
        "The set that gains the most lengths on average in the plan's race.",
        "Bộ skill tăng nhiều length nhất tính trung bình trong race của kế hoạch.",
    ),
    (
        "Each skill's gain is weighted by how often it triggers, so cheap, reliable skills win.",
        "Mức tăng của mỗi skill được nhân theo tần suất kích hoạt, nên skill rẻ và ổn định sẽ thắng.",
    ),
    (
        "The most skill evaluation points within the SP budget, for the uma's rank: an SS rank parent makes better sparks (uma.guide, Parenting). Points come from uma.guide's skill data. The game also scales skills tied to a distance or style by the uma's aptitude, which isn't modelled. No racing.",
        "Bộ skill có nhiều điểm đánh giá nhất trong ngân sách SP, theo rank của uma: parent hạng SS tạo spark tốt hơn (uma.guide, Parenting). Điểm lấy từ dữ liệu skill của uma.guide. Game cũng nhân skill gắn với cự ly hoặc style theo aptitude của uma, điều này chưa được mô hình hóa. Không chạy race.",
    ),
    (
        "Screening {} skills in realistic races…",
        "Đang sàng lọc {} skill trong các race thực tế…",
    ),
    (
        "Screened {} skills alone in realistic races (wit checks and rushing on); kept {} by gain and by gain per SP, plus every pinned and meta-backed one.",
        "Đã sàng lọc {} skill riêng lẻ trong các race thực tế (bật wit check và rushing); giữ {} theo mức tăng và mức tăng mỗi SP, cộng mọi skill đã ghim và được sheet meta ủng hộ.",
    ),
    ("📌 {} (pinned)", "📌 {} (đã ghim)"),
    (
        "Stopped: nothing else fits the {} SP left.",
        "Dừng: không còn skill nào vừa với {} SP còn lại.",
    ),
    (
        "Choosing skill {}: racing {} options on top of {} chosen…",
        "Chọn skill {}: đang đua {} lựa chọn trên {} skill đã chọn…",
    ),
    (
        "Stopped: the best next skill, {}, adds only {}.",
        "Dừng: skill tốt nhất tiếp theo, {}, chỉ thêm {}.",
    ),
    (", upgrading {}", ", nâng cấp {}"),
    (" (meta +{})", " (meta +{})"),
    (
        "{}. {}: {} on top of the set{}, for {} SP{},{} — {} SP left.",
        "{}. {}: {} cộng thêm vào bộ{}, với {} SP{},{} — còn {} SP.",
    ),
    (", best that fits", ", tốt nhất còn vừa"),
    (
        "Trying {} swaps (round {})…",
        "Đang thử {} hoán đổi (vòng {})…",
    ),
    ("Swap: {} out, {} in: {}.", "Hoán đổi: bỏ {}, thêm {}: {}."),
    (
        "No swap of one chosen skill for another does better.",
        "Không có hoán đổi skill nào cho kết quả tốt hơn.",
    ),
    (
        "Checking the set in {} races…",
        "Đang kiểm tra bộ skill trong {} race…",
    ),
    (
        "Checked in {} races: {} L (95%: {} to {}) against her unique alone. Their single gains add up to {} L: skills overlap and share the same stretches of the race.",
        "Đã kiểm tra trong {} race: {} L (95%: {} đến {}) so với riêng unique của cô ấy. Tổng mức tăng riêng của chúng là {} L: các skill chồng lấn và chia sẻ cùng những đoạn đường đua.",
    ),
    (
        "No umalord-plan block in that file.",
        "Tệp đó không có block umalord-plan.",
    ),
    ("No simulator data.", "Chưa có dữ liệu mô phỏng."),
    ("Unknown course.", "Không rõ đường đua."),
    // Game Audio (Phase 1 & 2)
    ("Game audio", "Âm thanh game"),
    (
        "Connect to local Uma Musume game installation files to enable Audio Player, Jukebox, and Live Music.",
        "Kết nối với tệp cài đặt game Uma Musume cục bộ để bật Audio Player, Jukebox và Live Music.",
    ),
    ("Enable Game Audio plug-in", "Bật plug-in Âm thanh game"),
    (
        "Enable Game Audio features using local game assets.",
        "Bật tính năng Âm thanh game sử dụng dữ liệu game cục bộ.",
    ),
    (
        "Game audio is currently disabled. Enable it above to configure and load game tracks.",
        "Tính năng âm thanh game hiện đang tắt. Bật ở trên để cấu hình và tải các bài nhạc trong game.",
    ),
    ("Game directory", "Thư mục game"),
    (
        "Path to the Persistent directory containing dat, meta, and master folders.",
        "Đường dẫn đến thư mục Persistent chứa các thư mục dat, meta và master.",
    ),
    ("e.g. C:\\...\\Persistent", "vd: C:\\...\\Persistent"),
    ("🔍 Auto-detect", "🔍 Dò tự động"),
    (
        "Scan for Global, Steam JP, and DMM JP installations",
        "Quét tìm các bản cài đặt Global, Steam JP và DMM JP",
    ),
    ("🔄 Reload", "🔄 Tải lại"),
    (
        "Reload manifest and master databases from disk",
        "Tải lại manifest và cơ sở dữ liệu master từ đĩa",
    ),
    ("Detected games", "Bản cài phát hiện"),
    (
        "Found game installations on this computer.",
        "Các bản cài đặt game tìm thấy trên máy tính này.",
    ),
    ("Valid", "Hợp lệ"),
    ("Incomplete", "Chưa đủ tệp"),
    (
        "Current status of the game data reader.",
        "Trạng thái hiện tại của trình đọc dữ liệu game.",
    ),
    ("No game directory selected.", "Chưa chọn thư mục game."),
    ("Idle. Ready to load.", "Sẵn sàng tải."),
    ("Scanning for installations…", "Đang quét tìm bản cài đặt…"),
    (
        "Loading manifest and master databases…",
        "Đang tải manifest và cơ sở dữ liệu master…",
    ),
    ("Loaded successfully.", "Đã tải thành công."),
    (
        "Manifest: {} audio entries · Master: {} live songs, {} jukebox tracks",
        "Manifest: {} mục âm thanh · Master: {} bài live, {} bài jukebox",
    ),
    ("Advanced: Key", "Nâng cao: Khóa giải mã"),
    (
        "Custom hex encryption key for meta database (optional).",
        "Khóa giải mã hex tùy chỉnh cho database meta (tùy chọn).",
    ),
    (
        "Leave blank to use standard game keys",
        "Để trống để dùng khóa chuẩn của game",
    ),
    ("▶ Play", "▶ Phát"),
    ("⏸ Pause", "⏸ Tạm dừng"),
    ("⏹ Stop", "⏹ Dừng"),
    ("Volume:", "Âm lượng:"),
    // Game Audio (Phase 3: Tab Music & Files sub-tab)
    ("🎵 Music", "🎵 Âm thanh game"),
    ("Music", "Âm thanh game"),
    (
        "Game audio library: browse sound files, jukebox songs, and live music.",
        "Thư viện âm thanh game: duyệt tệp âm thanh, bài hát jukebox và nhạc sân khấu live.",
    ),
    ("📁 Files", "📁 Tệp âm thanh"),
    ("📁 Files  {}", "📁 Tệp âm thanh  {}"),
    (
        "Browse and play game audio files (ACB/AWB)",
        "Duyệt và phát các tệp âm thanh của game (ACB/AWB)",
    ),
    ("📻 Jukebox", "📻 Hộp nhạc"),
    ("📻 Jukebox  {}", "📻 Hộp nhạc  {}"),
    (
        "Game jukebox songs (Phase 4)",
        "Bài hát trong Hộp nhạc (Phase 4)",
    ),
    ("🎤 Live", "🎤 Sân khấu Live"),
    ("🎤 Live  {}", "🎤 Sân khấu Live  {}"),
    (
        "Multi-channel live stage player (Phase 5)",
        "Trình phát nhạc sân khấu Live đa kênh (Phase 5)",
    ),
    (
        "Browse CRIWARE audio files from game storage (ACB cue sheets and AWB containers). Select a file to inspect cues, play, or export WAV.",
        "Duyệt các tệp âm thanh CRIWARE từ bộ lưu trữ game (ACB cue sheet và AWB container). Chọn một tệp để xem các track, phát hoặc xuất ra WAV.",
    ),
    (
        "Jukebox music collection: short and game-size versions with cuesheet linkage (scheduled for Phase 4).",
        "Bộ sưu tập bài hát Hộp nhạc: phiên bản ngắn và bản kích thước game liên kết qua cue sheet (dự kiến trong Phase 4).",
    ),
    (
        "Live performance stage player: multi-track mixer with karaoke lyrics and member line-up (scheduled for Phase 5).",
        "Trình phát biểu diễn sân khấu Live: bộ trộn đa track kèm lời karaoke và đội hình nhân vật (dự kiến trong Phase 5).",
    ),
    ("⏳ Exporting WAV...", "⏳ Đang xuất WAV..."),
    ("Filters", "Bộ lọc"),
    ("🔍 Search file name (Ctrl+F)", "🔍 Tìm tên tệp (Ctrl+F)"),
    ("CATEGORY", "PHÂN LOẠI"),
    (
        "Filter by game audio folder category",
        "Lọc theo thư mục phân loại âm thanh game",
    ),
    ("📋 All", "📋 Tất cả"),
    ("All sound files", "Tất cả tệp âm thanh"),
    ("🎵 BGM", "🎵 Nhạc nền"),
    ("Background music", "Nhạc nền"),
    ("🎬 Cutin", "🎬 Hoạt cảnh"),
    ("Cut-in scene sounds", "Âm thanh cắt cảnh"),
    ("🔔 Jingle", "🔔 Nhạc ngắn"),
    ("Short jingles and fanfares", "Nhạc ngắn và khúc dạo đầu"),
    ("Live music archives", "Kho nhạc sân khấu live"),
    ("⚙ System", "⚙ Hệ thống"),
    ("System sound effects", "Hiệu ứng âm thanh hệ thống"),
    ("🗣 Voice", "🗣 Giọng nói"),
    ("Character voice lines", "Giọng nói nhân vật"),
    ("STORAGE", "LƯU TRỮ"),
    (
        "Filter by local file download status",
        "Lọc theo trạng thái tải tệp trên máy",
    ),
    ("Downloaded files only", "Chỉ tệp đã tải về"),
    (
        "Only show audio files that are downloaded and present on disk",
        "Chỉ hiển thị các tệp âm thanh đã tải về và có sẵn trên ổ đĩa",
    ),
    ("Showing {} of {} files", "Đang hiện {} / {} tệp"),
    ("✕ Reset filters", "✕ Đặt lại bộ lọc"),
    ("Filtering audio files...", "Đang lọc danh sách tệp..."),
    ("No sound files found", "Không tìm thấy tệp âm thanh nào"),
    (
        "Try adjusting your search terms or clearing category filters.",
        "Thử điều chỉnh từ khóa tìm kiếm hoặc xóa bộ lọc phân loại.",
    ),
    ("Kind", "Loại"),
    ("Asset Name", "Tên tệp asset"),
    ("Size", "Kích thước"),
    ("Status", "Trạng thái"),
    ("✓ Ready", "✓ Sẵn sàng"),
    ("⏳ Missing", "⏳ Chưa tải"),
    (
        "Not downloaded in game. Download game data to play.",
        "Chưa tải trong game. Hãy tải thêm dữ liệu game để phát.",
    ),
    ("Track Details", "Chi tiết track"),
    ("Asset:", "Tệp asset:"),
    ("Length:", "Dung lượng:"),
    ("Storage hash:", "Hash lưu trữ:"),
    (
        "⚠️ File not downloaded in game",
        "⚠️ Tệp chưa được tải về trong game",
    ),
    (
        "This audio file is registered in the game's manifest database but its data file is not present on your PC. Please download additional assets within the game to enable playback.",
        "Tệp âm thanh này có trong manifest của game nhưng dữ liệu chưa được tải về máy của bạn. Hãy tải thêm tài nguyên trong game để có thể phát.",
    ),
    ("▶ Play cue #0", "▶ Phát cue #0"),
    ("💾 Export all WAV", "💾 Xuất toàn bộ WAV"),
    (
        "Export all waves in this file to exports/audio/",
        "Xuất tất cả các track trong tệp này ra thư mục exports/audio/",
    ),
    (
        "Queued all tracks for WAV export.",
        "Đã đưa tất cả track vào hàng đợi xuất WAV.",
    ),
    ("Wave Cues", "Danh sách Wave Cue"),
    ("Reading audio cues...", "Đang đọc các wave cue..."),
    ("Cannot read cues", "Không thể đọc cue"),
    (
        "No audio waves inside this container.",
        "Không có wave âm thanh nào trong container này.",
    ),
    (
        "Export this track as 16-bit PCM WAV",
        "Xuất track này thành file WAV PCM 16-bit",
    ),
    ("Play this cue", "Phát cue này"),
    ("Exporting to {}", "Đang xuất sang {}"),
    ("📻 Jukebox Music Player", "📻 Trình phát nhạc Hộp nhạc"),
    (
        "Browse and play in-game Jukebox music tracks in both Short and Game-size versions.",
        "Duyệt và phát các bài nhạc Hộp nhạc trong game ở cả phiên bản ngắn và bản game-size.",
    ),
    (
        "Loaded {} Jukebox tracks from master.mdb",
        "Đã nạp {} bài hát Jukebox từ master.mdb",
    ),
    (
        "Full player controls will be implemented in Phase 4.",
        "Trình phát đầy đủ sẽ được triển khai trong Phase 4.",
    ),
    (
        "🎤 Live Music Stage Player",
        "🎤 Trình phát nhạc Sân khấu Live",
    ),
    (
        "Multi-track playback mixer with karaoke lyrics synchronization and custom character vocal lineups.",
        "Bộ trộn phát nhạc đa track đồng bộ lời karaoke và tùy chỉnh đội hình giọng ca nhân vật.",
    ),
    (
        "Loaded {} Live performances from master.mdb",
        "Đã nạp {} bài biểu diễn Live từ master.mdb",
    ),
    (
        "Full score parsing and multi-track mixing will be implemented in Phase 5.",
        "Đọc sheet nhạc và trộn đa track đầy đủ sẽ được triển khai trong Phase 5.",
    ),
    ("Pause", "Tạm dừng"),
    ("Play", "Phát"),
    ("Stop", "Dừng"),
    ("Loop", "Lặp lại"),
    (
        "Seamless track repeat",
        "Lặp lại bài hát mượt mà không ngắt quãng",
    ),
    ("Close player", "Đóng trình phát"),
    // Phase 4 — Jukebox
    (
        "Game jukebox songs collection",
        "Bộ sưu tập bài hát Hộp nhạc",
    ),
    (
        "Jukebox music collection: short and game-size versions with cuesheet linkage and instant playback.",
        "Bộ sưu tập bài hát Hộp nhạc: phiên bản ngắn và bản kích thước game liên kết qua cue sheet và phát tức thì.",
    ),
    (
        "🔍 Search title or cue (Ctrl+F)",
        "🔍 Tìm tên bài hoặc cue sheet (Ctrl+F)",
    ),
    ("DEFAULT VERSION", "PHIÊN BẢN MẶC ĐỊNH"),
    (
        "Preferred playback version for quick-play",
        "Phiên bản ưu tiên khi bấm phát nhanh",
    ),
    ("⚡ Short", "⚡ Bản ngắn (Short)"),
    (
        "Shortened preview version (~20-35 seconds)",
        "Phiên bản rút gọn (~20-35 giây)",
    ),
    ("🎼 Game-size", "🎼 Bản đầy đủ (Game-size)"),
    (
        "Full in-game length track version",
        "Phiên bản đầy đủ độ dài trong game",
    ),
    ("AVAILABILITY", "TÌNH TRẠNG TẢI"),
    (
        "Filter by storage and visibility",
        "Lọc theo trạng thái tải về và hiển thị",
    ),
    ("Hide hidden tracks", "Ẩn bài bị ẩn"),
    (
        "Hide unreleased or secret jukebox tracks flagged as hidden",
        "Ẩn các bài hát chưa mở khóa hoặc bí mật được gắn cờ ẩn trong game",
    ),
    ("STATISTICS", "THỐNG KÊ"),
    (
        "Loaded jukebox songs overview",
        "Tổng quan danh sách bài hát Hộp nhạc",
    ),
    ("Total songs: {}", "Tổng số bài hát: {}"),
    ("Ready on disk: {}", "Sẵn sàng trên máy: {}"),
    ("↺ Reset filters", "↺ Đặt lại bộ lọc"),
    (
        "Reset all search queries and filters to default",
        "Đặt lại toàn bộ từ khóa tìm kiếm và bộ lọc về mặc định",
    ),
    ("💡 Jukebox Tip", "💡 Mẹo Hộp nhạc"),
    (
        "If a Short version is not downloaded in the game yet, UmaYu will automatically fallback to the Game-size version, and vice-versa.",
        "Nếu bản ngắn chưa được tải trong game, UmaYu sẽ tự động phát bản đầy đủ (Game-size) thay thế, và ngược lại.",
    ),
    (
        "No jukebox songs found",
        "Không tìm thấy bài hát nào trong Hộp nhạc",
    ),
    (
        "Try adjusting your search terms or unchecking 'Downloaded only' filter.",
        "Thử điều chỉnh từ khóa tìm kiếm hoặc bỏ chọn 'Chỉ tệp đã tải về'.",
    ),
    ("Downloaded only", "Chỉ bài hát đã tải về"),
    ("Showing {} songs", "Đang hiển thị {} bài hát"),
    ("Now playing: {}", "Đang phát: {}"),
    ("Song Title", "Tên bài hát"),
    ("Length", "Thời lượng"),
    ("Short", "Bản Short"),
    ("Game-size", "Bản Game"),
    (
        "Play Short version (auto-fallback to Game-size)",
        "Phát bản ngắn (tự động chuyển sang bản Game-size nếu thiếu)",
    ),
    (
        "Play Game-size version (auto-fallback to Short)",
        "Phát bản Game-size (tự động chuyển sang bản ngắn nếu thiếu)",
    ),
    ("Deselect song", "Bỏ chọn bài hát"),
    (
        "Music ID: #{} • Sort Order: {} • Hidden: {}",
        "Music ID: #{} • Thứ tự sắp xếp: {} • Bài ẩn: {}",
    ),
    ("⚡ Short Version", "⚡ Phiên bản ngắn (Short)"),
    ("🎼 Game-size Version", "🎼 Phiên bản đầy đủ (Game-size)"),
    ("✓ Ready on disk", "✓ Sẵn sàng trên máy"),
    ("⏳ Not downloaded in game", "⏳ Chưa tải trong game"),
    ("Cue sheet: {}", "Cue sheet: {}"),
    ("Length: {}", "Thời lượng: {}"),
    ("▶ Play Short", "▶ Phát bản Short"),
    ("💾 Export WAV", "💾 Xuất WAV"),
    (
        "Play the Short version (wave 0)",
        "Phát phiên bản ngắn (wave 0)",
    ),
    (
        "Short version not downloaded — will auto-fallback to Game-size version",
        "Bản ngắn chưa tải — sẽ tự động chuyển sang phát bản Game-size",
    ),
    (
        "Export Short version to WAV (exports/audio/jukebox/)",
        "Xuất bản ngắn sang tệp WAV (exports/audio/jukebox/)",
    ),
    ("▶ Play Game-size", "▶ Phát bản Game-size"),
    (
        "Play the Game-size version (wave 0)",
        "Phát phiên bản đầy đủ Game-size (wave 0)",
    ),
    (
        "Game-size version not downloaded — will auto-fallback to Short version",
        "Bản Game-size chưa tải — sẽ tự động chuyển sang phát bản ngắn",
    ),
    (
        "Export Game-size version to WAV (exports/audio/jukebox/)",
        "Xuất bản Game-size sang tệp WAV (exports/audio/jukebox/)",
    ),
    ("Cover", "Ảnh bìa"),
    (
        "Cover image not downloaded in game",
        "Ảnh bìa chưa được tải trong game",
    ),
    (
        "No cover image available for this song",
        "Không có ảnh bìa cho bài này",
    ),
    ("Cover image decode error", "Lỗi giải mã ảnh bìa"),
    ("Loading cover image...", "Đang tải ảnh bìa..."),
    (
        "Short version not downloaded. Playing Game-size version instead.",
        "Bản ngắn chưa được tải về. Tự động chuyển sang phát bản Game-size thay thế.",
    ),
    (
        "Game-size version not downloaded. Playing Short version instead.",
        "Bản Game-size chưa được tải về. Tự động chuyển sang phát bản ngắn thay thế.",
    ),
    (
        "Cannot export: file is not downloaded in game yet.",
        "Không thể xuất: tệp âm thanh chưa được tải về trong game.",
    ),
    (
        "Cuesheet not found in manifest.",
        "Không tìm thấy cue sheet trong manifest.",
    ),
    // Phase 5 — Live Music Player
    (
        "Multi-track live stage player",
        "Trình phát sân khấu Live đa kênh",
    ),
    (
        "Multi-track live stage player with synchronized karaoke lyrics and customizable character lineup.",
        "Trình phát sân khấu Live đa kênh với lời karaoke đồng bộ và tùy biến đội hình nhân vật.",
    ),
    (
        "Live performance stage player: multi-track mixer with karaoke lyrics and member line-up.",
        "Trình phát sân khấu Live: bộ trộn đa track kèm lời bài hát karaoke và tùy biến đội hình ca sĩ.",
    ),
    (
        "Search live song or ID (Ctrl+F)",
        "Tìm tên bài hát hoặc ID (Ctrl+F)",
    ),
    (
        "Loaded live songs overview",
        "Tổng quan danh sách bài hát Live",
    ),
    ("Total performances: {}", "Tổng số bài Live: {}"),
    ("Performers", "Đội hình"),
    ("Stage size: {} performers", "Sân khấu: {} ca sĩ"),
    ("Stage: {} performers", "Sân khấu: {} người"),
    ("Play Live performance", "Phát bài biểu diễn Live"),
    ("Deselect live performance", "Bỏ chọn bài biểu diễn Live"),
    ("AUDIO EFFECTS & SFX", "HIỆU ỨNG ÂM THANH & SFX"),
    (
        "Cheering & audience SFX vs clean instrumental",
        "Hiệu ứng tiếng reo hò cổ vũ so với bản nhạc nền sạch",
    ),
    ("🔊 SFX 01 (Cheer)", "🔊 SFX 01 (Cổ vũ)"),
    ("🔊 SFX 01 (Cổ vũ)", "🔊 SFX 01 (Cổ vũ)"),
    (
        "Cheering & sound effects track",
        "Bản nhạc nền có kèm tiếng reo hò và hiệu ứng âm thanh",
    ),
    ("🎵 SFX 02 (Clean)", "🎵 SFX 02 (Bản sạch)"),
    ("🎵 SFX 02 (Bản sạch)", "🎵 SFX 02 (Bản sạch)"),
    (
        "Clean instrumental track without audience cheer",
        "Bản nhạc nền sạch không kèm tiếng reo hò của khán giả",
    ),
    ("MASTER MUTE CONTROLS", "ĐIỀU KHIỂN TẮT TIẾNG TỔNG"),
    (
        "Independent mute controls for BGM and vocal channels",
        "Điều khiển tắt tiếng độc lập cho kênh nhạc nền và kênh giọng hát",
    ),
    (
        "🔇 Mute Oke (Vocals only)",
        "🔇 Tắt nhạc nền (Chỉ nghe giọng)",
    ),
    (
        "Mute background instrumental track to isolate character voices",
        "Tắt tiếng nhạc nền để chỉ nghe riêng giọng hát của các nhân vật",
    ),
    (
        "🔇 Mute Vocals (Instrumental only)",
        "🔇 Tắt giọng hát (Chỉ nghe nhạc)",
    ),
    (
        "Mute all vocal channels to listen to the karaoke instrumental",
        "Tắt tất cả các kênh giọng hát để thưởng thức nhạc nền hòa tấu karaoke",
    ),
    ("Lineup & Setup", "Đội hình & Cài đặt"),
    (
        "Select and configure lineup",
        "Chọn bài và cài đặt đội hình",
    ),
    ("▶ Play Live", "▶ Phát Live"),
    ("Resume Live", "Tiếp tục Live"),
    ("Loading...", "Đang tải..."),
    ("Pause live playback", "Tạm dừng phát Live"),
    (
        "Resume paused live playback",
        "Tiếp tục phát Live đang tạm dừng",
    ),
    (
        "Start multi-track live performance",
        "Bắt đầu phát bài biểu diễn Live đa kênh",
    ),
    ("Decoding live tracks...", "Đang giải mã âm thanh Live..."),
    (
        "Start or resume multi-track live performance",
        "Bắt đầu hoặc tiếp tục phát bài biểu diễn Live đa kênh",
    ),
    ("Export Live Mix WAV", "Xuất Live Mix WAV"),
    (
        "Export full multi-track live mix to exports/audio/live/",
        "Xuất toàn bộ bản hòa âm đa kênh Live ra thư mục exports/audio/live/",
    ),
    ("🎲 Randomize Lineup", "🎲 Ngẫu nhiên đội hình"),
    (
        "Randomly shuffle permitted characters for this performance",
        "Xáo trộn ngẫu nhiên các nhân vật được phép biểu diễn cho bài hát này",
    ),
    ("🔄 Reset Lineup", "🔄 Đặt lại đội hình"),
    (
        "Reset lineup to default stage configuration",
        "Khôi phục đội hình về cấu hình sân khấu ban đầu",
    ),
    (
        "🎤 Synchronized Karaoke Lyrics",
        "🎤 Lời bài hát Karaoke đồng bộ",
    ),
    (
        "Play a Live performance to see synchronized lyrics.",
        "Phát một bản Live để xem lời hát đồng bộ.",
    ),
    (
        "Play this Live performance to see synchronized lyrics.",
        "Phát bài Live này để xem lời hát đồng bộ.",
    ),
    (
        "Could not read lyrics data",
        "Không đọc được dữ liệu lời hát",
    ),
    (
        "This song has no lyrics data in the game files.",
        "Bài này không có dữ liệu lời hát trong tệp game.",
    ),
    (
        "Lyrics data is not downloaded in game yet.",
        "Dữ liệu lời hát chưa được tải về trong game.",
    ),
    (
        "This song has no lyrics (instrumental).",
        "Bài này không có lời hát (thuần hòa tấu).",
    ),
    ("Line {}/{}", "Dòng {}/{}"),
    ("STAGE PERFORMER LINEUP", "ĐỘI HÌNH BIỂU DIỄN TRÊN SÂN KHẤU"),
    (
        "Configure character assignment, singing mode, solo, and volume for each stage slot",
        "Cấu hình nhân vật, chế độ hát, solo và âm lượng cho từng vị trí trên sân khấu",
    ),
    ("Slot {} (Center)", "Vị trí {} (Trung tâm)"),
    ("Slot {}", "Vị trí {}"),
    ("⭐ Solo", "⭐ Solo"),
    (
        "Solo this performer (mutes other non-solo singers)",
        "Hát đơn ca sĩ này (tạm tắt các ca sĩ khác không bật solo)",
    ),
    ("Auto (Part)", "Tự động (Nhịp)"),
    (
        "Follows stage part triggers dynamically",
        "Tự động hát hoặc nghỉ theo đúng nhịp trigger của bài hát",
    ),
    ("Main", "Hát chính"),
    ("Main (Chính)", "Hát chính"),
    (
        "Force sing main vocal track (wave 0)",
        "Bắt buộc hát track giọng chính (wave 0) xuyên suốt",
    ),
    ("Extra", "Hát bè/phụ"),
    ("Extra (Phụ)", "Hát bè/phụ"),
    (
        "Force sing extra vocal track (wave 1)",
        "Bắt buộc hát track bè/hòa âm phụ (wave 1) xuyên suốt",
    ),
    ("Merge", "Cả hai giọng"),
    ("Merge (Cả hai)", "Cả hai giọng"),
    (
        "Merge and sing both main and extra vocals",
        "Hòa trộn và phát cả giọng chính lẫn giọng bè",
    ),
    ("Mute", "Tắt tiếng"),
    ("Mute (Tắt)", "Tắt tiếng"),
    (
        "Mute this performer completely",
        "Tắt hoàn toàn tiếng ca sĩ ở vị trí này",
    ),
    ("Ready on disk", "Sẵn sàng trên máy"),
    (
        "Missing vocal file in game",
        "Chưa tải tệp giọng hát trong game",
    ),
    (
        "No live performances found",
        "Không tìm thấy bài biểu diễn Live nào",
    ),
    ("Singing mode: {}", "Chế độ hát: {}"),
    ("Active singers: {}", "Đang hát: {}"),
    (
        "Live oke track missing on disk. Please download it in game.",
        "Tệp nhạc nền Live chưa có trên máy. Hãy tải về trong game.",
    ),
    ("Play cue #0", "Phát cue #0"),
    (
        "Only show songs that have at least one audio file downloaded on disk",
        "Chỉ hiển thị các bài hát có ít nhất một tệp âm thanh đã tải về trên máy",
    ),
    ("Yes", "Có"),
    ("No", "Không"),
    ("Asset: {}", "Tệp asset: {}"),
    ("SEARCH LIVE", "TÌM KIẾM LIVE"),
    ("Showing {} performances", "Đang hiển thị {} bài biểu diễn"),
    ("AUDIO FX", "HIỆU ỨNG ÂM THANH"),
    ("Play Live", "Phát Live"),
    ("💾 Export Live WAV", "💾 Xuất live WAV"),
    ("Show lyrics", "Hiện phụ đề"),
    (
        "Toggle synchronized karaoke lyrics display",
        "Bật/tắt hiển thị lời bài hát karaoke đồng bộ",
    ),
    ("🎤 Main", "🎤 Hát chính"),
    ("🎤 [Main Vocal]", "🎤 [Hát chính]"),
    (
        "This performer is forced to sing the main vocal",
        "Ca sĩ này đang được ép hát giọng chính",
    ),
    (
        "Currently forced as main vocal. Click to revert to Auto (Part).",
        "Đang ép hát giọng chính. Nhấn để quay lại Tự động (Nhịp).",
    ),
    (
        "Set this Uma as the only main vocal; other slots revert to Auto (Part).",
        "Đặt Uma này làm giọng chính duy nhất; các vị trí khác quay về Tự động (Nhịp).",
    ),
    ("🎤 Main vocal:", "🎤 Hát chính:"),
    (
        "Main vocal voice file is not downloaded in game yet.",
        "Tệp giọng hát chính chưa tải về trong game.",
    ),
    ("No vocal data", "Không có dữ liệu giọng hát"),
    ("Chara #{}", "Nhân vật #{}"),
    ("Main vocal", "Giọng chính"),
    (
        "Toggle the main vocal wave (Wave 0) for this performer. When off, only extra/harmony voice plays if active.",
        "Bật/tắt riêng wave giọng chính (Wave 0) của ca sĩ này. Khi tắt, chỉ phát giọng phụ/hòa âm nếu có.",
    ),
    ("🔇 [Main Off]", "🔇 [Tắt giọng chính]"),
    (
        "Main vocal wave is muted for this performer",
        "Wave giọng chính của ca sĩ này đã bị tắt",
    ),
    // Phase 5 — WAV Export Directory Customization & Quick Explorer Access
    (
        "Export all waves in this file to exports/audio/files/",
        "Xuất tất cả các track trong tệp này ra thư mục exports/audio/files/",
    ),
    (
        "Queued all tracks for WAV export to {}.",
        "Đã xếp hàng xuất tất cả track WAV vào {}.",
    ),
    ("📂 Export folder", "📂 Thư mục xuất"),
    (
        "Open the WAV audio export directory in Windows Explorer",
        "Mở thư mục xuất âm thanh WAV trong Windows Explorer",
    ),
    ("Export directory", "Thư mục xuất"),
    (
        "Custom base folder where exported WAV files are saved (files, jukebox, live).",
        "Thư mục gốc tùy chỉnh lưu trữ các tệp WAV xuất ra (files, jukebox, live).",
    ),
    (
        "Reset export directory to default (exports/audio)",
        "Đặt lại thư mục xuất về mặc định (exports/audio)",
    ),
    (
        "Open export folder in Windows Explorer",
        "Mở thư mục xuất trong Windows Explorer",
    ),
    ("📂 Open folder", "📂 Mở thư mục"),
    ("🔄 Reset", "🔄 Đặt lại"),
    // Phase 6 — Dual Global & JP Data Catalogs & Rapid Region Switching
    (
        "Switch to Global game data",
        "Chuyển sang dữ liệu game bản Global",
    ),
    ("Switch to JP game data", "Chuyển sang dữ liệu game bản JP"),
    (
        "game directory is not configured.",
        "thư mục game chưa được cấu hình.",
    ),
    (
        "Please configure the game Persistent directory in Settings → Game audio.",
        "Vui lòng cấu hình thư mục Persistent của game trong Cài đặt → Âm thanh game.",
    ),
    (
        "Please configure it in Settings → Game audio.",
        "Vui lòng cấu hình thư mục trong Cài đặt → Âm thanh game.",
    ),
    ("Loading game data", "Đang tải dữ liệu game"),
    ("⚙ Open Settings", "⚙ Mở Cài đặt"),
    ("↻ Rescan", "↻ Quét lại"),
    ("↻ Scanning disk...", "↻ Đang quét ổ đĩa..."),
    (
        "Rescan game files on disk to update downloaded status",
        "Quét lại các tệp game trên ổ đĩa để cập nhật trạng thái đã tải về",
    ),
    ("Active region", "Phiên bản hoạt động"),
    (
        "Select active game data region (Global or JP) used in Music.",
        "Chọn phiên bản dữ liệu game hoạt động (Global hoặc JP) dùng trong Âm thanh game.",
    ),
    ("Use Global game data", "Sử dụng dữ liệu game bản Global"),
    ("Use JP game data", "Sử dụng dữ liệu game bản JP"),
    ("Global version", "Phiên bản Global"),
    ("Global directory", "Thư mục Global"),
    (
        "Path to the Persistent directory containing dat, meta, and master folders for Global.",
        "Đường dẫn đến thư mục Persistent chứa dat, meta và master của bản Global.",
    ),
    (
        "e.g. C:\\...\\LocalLow\\Cygames\\umamusume",
        "vd: C:\\...\\LocalLow\\Cygames\\umamusume",
    ),
    ("📁 Browse…", "📁 Duyệt…"),
    (
        "Select Global game directory via folder picker",
        "Chọn thư mục game Global bằng cửa sổ chọn thư mục",
    ),
    ("Select Global Game Directory", "Chọn thư mục game Global"),
    ("🔄 Reload Global", "🔄 Tải lại Global"),
    (
        "Reload Global manifest and master databases from disk",
        "Tải lại manifest và cơ sở dữ liệu master của Global từ đĩa",
    ),
    (
        "Couldn't save settings.json: check that the file isn't locked or read-only.",
        "Không lưu được settings.json: hãy kiểm tra tệp không bị khóa hoặc chỉ đọc.",
    ),
    (
        "No Global directory configured.",
        "Chưa cấu hình thư mục game Global.",
    ),
    ("Scanning…", "Đang quét…"),
    ("Loading Global database…", "Đang nạp database Global…"),
    (
        "✓ Global: {} audio entries · {} live songs, {} jukebox tracks",
        "✓ Global: {} mục âm thanh · {} bài live, {} bài jukebox",
    ),
    ("JP version", "Phiên bản JP"),
    ("JP directory", "Thư mục JP"),
    (
        "Path to the Persistent directory containing dat, meta, and master folders for JP (Steam or DMM).",
        "Đường dẫn đến thư mục Persistent chứa dat, meta và master của bản JP (Steam hoặc DMM).",
    ),
    (
        "e.g. C:\\...\\UmamusumePrettyDerby_Jpn or DMM Persistent",
        "vd: C:\\...\\UmamusumePrettyDerby_Jpn hoặc DMM Persistent",
    ),
    (
        "Select JP game directory via folder picker",
        "Chọn thư mục game JP bằng cửa sổ chọn thư mục",
    ),
    ("Select JP Game Directory", "Chọn thư mục game JP"),
    ("🔄 Reload JP", "🔄 Tải lại JP"),
    (
        "Reload JP manifest and master databases from disk",
        "Tải lại manifest và cơ sở dữ liệu master của JP từ đĩa",
    ),
    (
        "No JP directory configured.",
        "Chưa cấu hình thư mục game JP.",
    ),
    ("Loading JP database…", "Đang nạp database JP…"),
    (
        "✓ JP: {} audio entries · {} live songs, {} jukebox tracks",
        "✓ JP: {} mục âm thanh · {} bài live, {} bài jukebox",
    ),
    ("Game discovery", "Tìm kiếm bản cài game"),
    (
        "Scan for installed Global and JP game clients.",
        "Quét tìm các bản cài đặt game Global và JP trên máy.",
    ),
    (
        "Click to assign as game directory",
        "Nhấn để chọn làm thư mục game",
    ),
    // Phase 7 — Uma Character Avatars in Live Stage
    ("Performer avatar", "Ảnh đại diện ca sĩ"),
    ("Main vocal avatar", "Ảnh đại diện ca sĩ chính"),
    ("★ Center", "★ Vị trí trung tâm"),
    ("STAGE PERFORMER LINEUP", "ĐỘI HÌNH BIỂU DIỄN SÂN KHẤU"),
    (
        "Uma avatar (game asset or packaged art)",
        "Ảnh đại diện Uma (ảnh từ game hoặc tài nguyên đóng gói)",
    ),
    // Phase 8 — In-game Full Resource Download Advisory Notice
    (
        "Recommendation: Open the {} game and download full in-game data so audio tracks, vocals, lyrics, and jacket/character art are fully available.",
        "Khuyến nghị: Hãy mở game {} và tải đầy đủ tài nguyên trong game để bài hát, giọng ca sĩ, lời hát và ảnh bìa/avatar hoạt động đầy đủ nhất.",
    ),
    (
        "Missing game assets may cause certain songs, vocals, lyrics, or jacket/character images to be unavailable in Music.",
        "Nếu thiếu tài nguyên game, một số bài hát, giọng ca sĩ, lời hát hoặc ảnh bìa/avatar có thể không hiển thị hoặc không phát được trong Âm thanh game.",
    ),
    // Phase 9 — Vocal Mode & Singer Selection in Live Stage
    ("Vocal mode:", "Chế độ giọng hát:"),
    ("🎤 Solo Vocal", "🎤 Đơn ca"),
    ("👥 Full Cast (Auto Part)", "👥 Hợp ca (Auto Part)"),
    ("🎼 Instrumental", "🎼 Nhạc nền"),
    ("⚙ Custom", "⚙ Tùy chỉnh"),
    (
        "Choose one Uma as exclusive main singer; mute all other slots",
        "Chọn một Uma làm người hát chính duy nhất; tắt tất cả các vị trí khác",
    ),
    (
        "Perform original stage score triggers across all slots",
        "Biểu diễn theo kịch bản phân bè gốc của sân khấu trên tất cả vị trí",
    ),
    (
        "Mute all singers and play instrumental accompaniment only",
        "Tắt toàn bộ ca sĩ và chỉ phát nhạc đệm không lời",
    ),
    ("Solo singer:", "Ca sĩ đơn ca:"),
    ("🎤 Set as Solo", "🎤 Chọn đơn ca"),
    ("🎤 Solo [Active]", "🎤 Đơn ca [Bật]"),
    (
        "Currently the exclusive main singer. Click to mute and switch to Instrumental.",
        "Đang là ca sĩ đơn ca duy nhất. Bấm để tắt và chuyển sang Nhạc nền.",
    ),
    (
        "Set this performer as the exclusive main singer; mutes all other stage slots.",
        "Chọn ca sĩ này làm người hát chính duy nhất; tắt toàn bộ các vị trí sân khấu khác.",
    ),
    (
        "🎼 Instrumental mode (No vocal selected). Playing live will play the accompaniment only. Select [🎤 Solo Vocal] or [👥 Full Cast] to enable singing.",
        "🎼 Chế độ Nhạc nền (Chưa chọn ca sĩ). Khi phát sẽ chỉ có nhạc đệm không lời. Chọn [🎤 Đơn ca] hoặc [👥 Hợp ca] để bật giọng hát.",
    ),
    (
        "🎤 Solo Vocal: {} (Slot {}). All other stage slots are muted for clean single-singer playback.",
        "🎤 Đơn ca: {} (Vị trí {}). Toàn bộ các vị trí khác đã được tắt để phát đơn ca chuẩn xác.",
    ),
    (
        "👥 Full Cast (Auto Part): All performers sing according to original stage part triggers.",
        "👥 Hợp ca (Auto Part): Tất cả ca sĩ biểu diễn theo kịch bản phân bè gốc của sân khấu.",
    ),
    (
        "ℹ This live song has no vocal data in game files (Instrumental only).",
        "ℹ Bài hát này không có dữ liệu giọng hát trong game (Chỉ phát nhạc nền).",
    ),
    (
        "⚠ Voice file is not downloaded in game yet.",
        "⚠ Tệp giọng hát chưa được tải về trong game.",
    ),
    ("#{0} • {1} members", "#{0} • {1} ca sĩ"),
    ("(Slot {})", "(Vị trí {})"),
    ("★ Slot {} (Center)", "★ Vị trí {} (Trung tâm)"),
    ("🎤 Main vocal", "🎤 Hát chính"),
    ("{0} - {1} (Slot {2})", "{0} - {1} (Vị trí {2})"),
    ("{0} - {1} (Slot {2}) · {3}", "{0} - {1} (Vị trí {2}) · {3}"),
    ("Active voices: {}", "Giọng đang hát: {}"),
    ("Exported: {}", "Đã xuất: {}"),
    ("Music track", "Bản nhạc"),
    // Phase 3 — Music Beta notice & labeling
    ("Beta", "Beta"),
    ("(Beta)", "(Beta)"),
    ("🎵 Music (Beta)", "🎵 Âm nhạc (Beta)"),
    ("🎵 Music Feature (Beta)", "🎵 Tính năng Âm nhạc (Beta)"),
    (
        "The Music and Game audio player is currently in Beta. It reads local game files offline to provide audio preview, Jukebox songs, and multi-track Live performances.",
        "Trình phát âm thanh game và tính năng Âm nhạc hiện đang trong giai đoạn Beta. Tính năng này đọc các tệp game cục bộ ngoại tuyến để phát thử âm thanh, bài hát Jukebox và trình diễn Live đa kênh.",
    ),
    (
        "Compatibility and available tracks depend on your locally downloaded game assets. You can always review this information in Settings → Game audio.",
        "Khả năng tương thích và các bản nhạc khả dụng phụ thuộc vào tài nguyên game bạn đã tải về cục bộ. Bạn luôn có thể xem lại thông tin này trong Cài đặt → Âm thanh game.",
    ),
    (
        "The Music and Game audio player is currently in Beta. It reads local game files offline to provide audio preview, Jukebox songs, and multi-track Live performances. Compatibility and available tracks depend on your locally downloaded game assets.",
        "Trình phát âm thanh game và tính năng Âm nhạc hiện đang trong giai đoạn Beta. Tính năng này đọc các tệp game cục bộ ngoại tuyến để phát thử âm thanh, bài hát Jukebox và trình diễn Live đa kênh. Khả năng tương thích và các bản nhạc khả dụng phụ thuộc vào tài nguyên game bạn đã tải về cục bộ.",
    ),
    ("Got it", "Đã hiểu"),
    // Phase 6 — Music Live overall vocal volume & startup default
    ("Vocal volume:", "Âm lượng vocal:"),
    (
        "Overall volume for all live performers; scales per-slot volumes",
        "Âm lượng chung cho toàn bộ ca sĩ Live; tỷ lệ với âm lượng từng vị trí",
    ),
    // Winning Live Viewer (Phase 1 — Plug-in framework, Tab::Live, settings, onboarding, credits)
    ("Live", "Live"),
    ("🎬 Live", "🎬 Live"),
    ("Live (Beta)", "Live (Beta)"),
    (
        "Winning Live viewer: browse songs, preview stages, and customize performer lineups.",
        "Trình xem Winning Live: duyệt bài hát, xem trước sân khấu và tùy chỉnh đội hình biểu diễn.",
    ),
    (
        "Winning Live concert viewer: customize stage lineup and costumes, and watch synchronized live performances.",
        "Trình xem concert Winning Live: tùy chỉnh đội hình sân khấu, trang phục và xem biểu diễn live đồng bộ.",
    ),
    (
        "Show or hide the Live tab (when Winning Live viewer is enabled)",
        "Hiện hoặc ẩn tab Live (khi bật trình xem Winning Live)",
    ),
    ("Studio", "Phòng thu"),
    ("🎬 Studio", "🎬 Phòng thu"),
    ("🎬 Studio  {}", "🎬 Phòng thu  {}"),
    ("🎭 Studio", "🎭 Phòng thu"),
    (
        "Customize stage lineup, costumes, and watch the Winning Live performance",
        "Tùy chỉnh đội hình sân khấu, trang phục và xem màn trình diễn Winning Live",
    ),
    (
        "Stage preview, camera modes, and performer lineup controls",
        "Xem trước sân khấu, chế độ camera và điều khiển đội hình biểu diễn",
    ),
    (
        "Stage preview, camera modes, and performer lineup controls.",
        "Xem trước sân khấu, chế độ camera và điều khiển đội hình biểu diễn.",
    ),
    ("Songs", "Bài hát"),
    ("🎵 Songs", "🎵 Bài hát"),
    ("🎵 Songs  {}", "🎵 Bài hát  {}"),
    ("🎶 Songs", "🎶 Bài hát"),
    ("🎶 Songs  {}", "🎶 Bài hát  {}"),
    (
        "Browse live concert catalog and select a song to perform",
        "Duyệt danh mục concert live và chọn bài hát để biểu diễn",
    ),
    ("⚙ Settings", "⚙ Cài đặt"),
    (
        "Open Game audio & Winning Live settings",
        "Mở cài đặt Âm thanh game & Winning Live",
    ),
    (
        "Winning Live stage studio: customize performer lineup, outfits, and watch synchronized concert performances.",
        "Phòng thu sân khấu Winning Live: tùy chỉnh đội hình ca sĩ, trang phục và xem biểu diễn concert đồng bộ.",
    ),
    (
        "Concert song catalog: browse available live tracks from local game data and inspect member formations.",
        "Danh mục bài hát concert: duyệt các bản nhạc live từ dữ liệu game cục bộ và xem đội hình thành viên.",
    ),
    (
        "Set up your game folder for Winning Live",
        "Thiết lập thư mục game cho Winning Live",
    ),
    (
        "Winning Live uses the same local game Persistent directory as Game audio. Configure it in Settings → Game audio to load live concerts.",
        "Winning Live dùng chung thư mục Persistent cục bộ của game với Âm thanh game. Hãy cấu hình trong Cài đặt → Âm thanh game để tải các buổi diễn live.",
    ),
    ("Game data is ready to load", "Dữ liệu game đã sẵn sàng tải"),
    (
        "Load the local game manifest and master database to browse Winning Live songs and stage formations.",
        "Tải manifest và cơ sở dữ liệu master cục bộ của game để duyệt bài hát Winning Live và đội hình sân khấu.",
    ),
    ("🔄 Load game data", "🔄 Tải dữ liệu game"),
    ("Winning Live Studio", "Phòng thu Winning Live"),
    (
        "Select a concert track and configure your stage lineup to preview the formation.",
        "Chọn một bài hát concert và cấu hình đội hình sân khấu để xem trước vị trí đứng.",
    ),
    ("Winning Live Song Catalog", "Danh mục bài hát Winning Live"),
    (
        "Live song catalog, formation permissions, and costume options will appear here.",
        "Danh mục bài hát live, quyền chọn nhân vật và tùy chọn trang phục sẽ hiển thị tại đây.",
    ),
    (
        "Winning Live song catalog with multi-track vocal parts",
        "Danh mục bài hát Winning Live với các phân đoạn vocal đa kênh",
    ),
    (
        "Winning Live song catalog with multi-track vocal parts and performer lineup.",
        "Danh mục bài hát Winning Live với các phân đoạn vocal đa kênh và đội hình biểu diễn.",
    ),
    (
        "Stage preview, camera mode switcher, and performer lineup configuration for Winning Live concerts.",
        "Xem trước sân khấu, chuyển đổi chế độ camera và cấu hình đội hình biểu diễn cho buổi diễn Winning Live.",
    ),
    (
        "Winning Live song catalog with multi-track vocal parts, jacket art, and performer slots.",
        "Danh mục bài hát Winning Live kèm các phân đoạn vocal đa kênh, ảnh bìa và vị trí biểu diễn.",
    ),
    ("🎬 Winning Live Studio", "🎬 Phòng thu Winning Live"),
    (
        "Preview Winning Live stages, customize performer lineups, and switch camera modes.",
        "Xem trước sân khấu Winning Live, tùy chỉnh đội hình biểu diễn và chuyển đổi chế độ camera.",
    ),
    (
        "Loaded {} Winning Live performances from master.mdb",
        "Đã nạp {} màn biểu diễn Winning Live từ master.mdb",
    ),
    (
        "Select a song in the Songs sub-tab or configure stage slots once catalog loading completes.",
        "Chọn một bài hát ở tab phụ Bài hát hoặc cấu hình vị trí sân khấu khi nạp danh mục hoàn tất.",
    ),
    ("🎵 Winning Live Songs", "🎵 Bài hát Winning Live"),
    (
        "Browse the in-game Winning Live concert catalog, inspect multi-track vocal parts, and launch stage playback.",
        "Duyệt danh mục buổi diễn Winning Live trong game, xem phân đoạn vocal đa kênh và khởi chạy phát sân khấu.",
    ),
    (
        "🎬 Winning Live Viewer (Beta)",
        "🎬 Trình xem Winning Live (Beta)",
    ),
    (
        "The Winning Live Viewer is currently in Beta. It reads local game files offline to preview Winning Live stages, songs, multi-track vocal parts, and performer lineups.",
        "Trình xem Winning Live hiện đang ở giai đoạn Beta. Tính năng đọc các tệp game cục bộ ngoại tuyến để xem trước sân khấu Winning Live, bài hát, phân đoạn vocal đa kênh và đội hình biểu diễn.",
    ),
    ("Winning Live", "Winning Live"),
    (
        "Enable the Winning Live viewer plug-in (🎬 Live tab).",
        "Bật plug-in trình xem Winning Live (tab 🎬 Live).",
    ),
    (
        "Enable Winning Live viewer plug-in",
        "Bật plug-in trình xem Winning Live",
    ),
    ("Winning Live reference", "Tham khảo Winning Live"),
    (
        "UmaViewer by katboi01: design inspiration for the local Winning Live concert viewer concept (clean-room implementation)",
        "UmaViewer của katboi01: nguồn cảm hứng thiết kế cho ý tưởng trình xem concert Winning Live cục bộ (triển khai clean-room)",
    ),
    (
        "🎬 How about live concerts?",
        "🎬 Thêm sân khấu biểu diễn Live thì sao?",
    ),
    (
        "The optional Winning Live viewer plug-in lets you preview concert stages, songs, multi-track vocal parts, and performer lineups from your local game install, 100% offline. It is off by default.",
        "Plug-in trình xem Winning Live tùy chọn giúp bạn xem trước sân khấu concert, bài hát, các phân đoạn vocal đa kênh và đội hình biểu diễn từ bản cài game trên máy, ngoại tuyến 100%. Tắt theo mặc định.",
    ),
    (
        "Enable the Winning Live viewer plug-in",
        "Bật plug-in trình xem Winning Live",
    ),
    (
        "💡 Uses the same local game folder configured in ⚙ Settings → Game audio.",
        "💡 Dùng chung thư mục game cục bộ được cấu hình trong ⚙ Cài đặt → Âm thanh game.",
    ),
    (
        "Switch tabs: Home, Collection, Career, Ask, Music, Live",
        "Chuyển tab: Trang chủ, Bộ sưu tập, Career, Hỏi đáp, Âm thanh game, Live",
    ),
    (
        "Switch tabs: Home, Collection, Career, Ask, Live",
        "Chuyển tab: Trang chủ, Bộ sưu tập, Career, Hỏi đáp, Live",
    ),
    // Winning Live Viewer (Phase 2 — Live catalog, livesettings, lineup & costume customizer, 2D stage diagram)
    ("CONCERT TRACKS", "DANH SÁCH BÀI HÁT CONCERT"),
    (
        "Fold the song list away for more stage room",
        "Thu gọn danh sách bài hát để mở rộng không gian sân khấu",
    ),
    (
        "Search song title or ID (Ctrl+F)",
        "Tìm tên bài hát hoặc ID (Ctrl+F)",
    ),
    ("Has vocals", "Có vocal"),
    ("Showing {} / {} concerts", "Hiển thị {} / {} buổi diễn"),
    ("▶ {}", "▶ {}"),
    (
        "Show the song list sidebar",
        "Hiện thanh bên danh sách bài hát",
    ),
    ("Select a concert song…", "Chọn một bài hát concert…"),
    (
        "Select a concert track from the song list to preview its stage formation and customize performers.",
        "Chọn một bài hát concert từ danh sách để xem trước sơ đồ sân khấu và tùy chỉnh đội hình biểu diễn.",
    ),
    ("👥 {} Performers", "👥 {} Ca sĩ"),
    ("🏟 Stage {}", "🏟 Sân khấu {}"),
    (
        "👗 Default Outfit: {} (#{})",
        "👗 Trang phục mặc định: {} (#{})",
    ),
    ("🎤 Vocals ready: {} / {}", "🎤 Vocal sẵn sàng: {} / {}"),
    (
        "📺 {} Monitors · 🔦 {} Projectors",
        "📺 {} Màn hình · 🔦 {} Máy chiếu",
    ),
    (
        "Randomly assign permitted characters across all stage slots",
        "Ngẫu nhiên chọn các nhân vật được phép cho toàn bộ vị trí trên sân khấu",
    ),
    ("👗 Default Costumes", "👗 Trang phục mặc định"),
    (
        "Reset all performers to the song's default concert outfit",
        "Đặt lại toàn bộ ca sĩ về trang phục concert mặc định của bài hát",
    ),
    (
        "Restore default character formation and costumes for this song",
        "Khôi phục đội hình nhân vật và trang phục mặc định cho bài hát này",
    ),
    ("🏟 Show Stage", "🏟 Hiện sân khấu"),
    (
        "Toggle stage backdrop, monitors, spotlights, and formation arcs",
        "Bật/tắt phông nền sân khấu, màn hình, đèn chiếu và vòng cung đội hình",
    ),
    ("🎵 Open in Music Live", "🎵 Mở trong Music Live"),
    (
        "Open this track and lineup in the Music → Live multi-track audio mixer",
        "Mở bài hát và đội hình này trong bộ trộn âm thanh đa kênh Âm nhạc → Live",
    ),
    (
        "🏟 2D STAGE FORMATION DIAGRAM",
        "🏟 SƠ ĐỒ ĐỘI HÌNH SÂN KHẤU 2D",
    ),
    ("🎬 3D STAGE VIEWPORT", "🎬 KHUNG NHÌN SÂN KHẤU 3D"),
    ("🗺 Switch to 2D Lite", "🗺 Chuyển sang 2D Lite"),
    ("🎬 Switch to 3D Stage", "🎬 Chuyển sang Sân khấu 3D"),
    ("↺ Reset Cam", "↺ Đặt lại Camera"),
    ("💃 Dance", "💃 Nhảy theo bài"),
    ("⏳ Loading dance ({})...", "⏳ Đang tải vũ đạo ({})..."),
    (
        "Toggle dance motion synced to the song",
        "Bật/tắt vũ đạo đồng bộ theo bài hát",
    ),
    (
        "Dance motion sections on the seek bar (intro → verse 1 → verse 2 → final chorus)",
        "Các đoạn vũ đạo trên thanh tua (intro → đoạn 1 → đoạn 2 → điệp khúc cuối)",
    ),
    (
        "🖱 Drag to orbit • Scroll to zoom",
        "🖱 Kéo chuột: Xoay • Cuộn: Thu phóng",
    ),
    (
        "Winning Live 3D Render Scale",
        "Tỷ lệ kết xuất 3D Winning Live",
    ),
    (
        "Resolution scaling for the 3D concert stage viewport (lower for higher performance on integrated GPUs).",
        "Tỷ lệ độ phân giải cho khung nhìn 3D sân khấu (giảm để mượt hơn trên GPU tích hợp).",
    ),
    (
        "Click any performer on stage to customize their character & outfit below",
        "Bấm vào bất kỳ ca sĩ nào trên sân khấu để tùy chỉnh nhân vật & trang phục bên dưới",
    ),
    ("STAGE #{}  •  {}", "SÂN KHẤU #{}  •  {}"),
    ("LIVE STAGE  •  {}", "SÂN KHẤU LIVE  •  {}"),
    (
        "▲  AUDIENCE / FRONT OF STAGE  ▲",
        "▲  KHÁN GIẢ / PHÍA TRƯỚC SÂN KHẤU  ▲",
    ),
    (
        "{} — {}\n👗 {} (#{})\n🎤 Vocal: {}",
        "{} — {}\n👗 {} (#{})\n🎤 Vocal: {}",
    ),
    (
        "👥 PERFORMER LINEUP & COSTUME CUSTOMIZER",
        "👥 TÙY CHỈNH ĐỘI HÌNH & TRANG PHỤC BIỂU DIỄN",
    ),
    (
        "{} permitted characters for this song",
        "{} nhân vật được phép biểu diễn bài hát này",
    ),
    ("★ Center (Pos #1)", "★ Center (Vị trí #1)"),
    ("Pos #{} (Stage L→R #{})", "Vị trí #{} (Sân khấu T→P #{})"),
    ("Uma:", "Uma:"),
    ("🎤 Ready", "🎤 Sẵn sàng"),
    ("🎤 Vocal Ready", "🎤 Đã có Vocal"),
    ("⏳ No Vocal File", "⏳ Chưa có tệp Vocal"),
    (
        "Vocal track AWB for this character is not downloaded on disk yet",
        "Tệp âm thanh vocal AWB của nhân vật này chưa được tải về ổ đĩa",
    ),
    ("👗 Outfit:", "👗 Trang phục:"),
    ("★ Song Default", "★ Mặc định bài hát"),
    ("Signature", "Trang phục riêng"),
    ("Common", "Trang phục chung"),
    ("💇 Head:", "💇 Kiểu đầu:"),
    ("★ Outfit Pair", "★ Đi kèm trang phục"),
    ("✅ 3D Ready", "✅ Sẵn sàng 3D"),
    ("⏳ 3D Not Downloaded", "⏳ Chưa tải asset 3D"),
    (
        "Body or head 3D bundle for this outfit is not downloaded yet; the stage falls back to a default body",
        "Bundle 3D thân hoặc đầu của trang phục này chưa được tải về; sân khấu sẽ dùng thân mặc định thay thế",
    ),
    (
        "Hairstyle / head variant for this performer (pairs automatically with the selected outfit)",
        "Kiểu tóc / biến thể đầu của thành viên này (tự động đi kèm trang phục đang chọn)",
    ),
    (
        "Search song title, music ID, or stage ID (Ctrl+F)",
        "Tìm tên bài hát, ID nhạc hoặc ID sân khấu (Ctrl+F)",
    ),
    (
        "Showing {} / {} concerts  •  {} ready on disk",
        "Hiển thị {} / {} buổi diễn  •  {} sẵn sàng trên đĩa",
    ),
    (
        "No concert tracks match your filters",
        "Không có bài hát concert nào khớp bộ lọc",
    ),
    (
        "Try clearing the search query or unchecking 'Downloaded only'.",
        "Hãy thử xóa từ khóa tìm kiếm hoặc bỏ chọn 'Chỉ hiện đã tải'.",
    ),
    ("Members", "Thành viên"),
    ("Default Outfit", "Trang phục mặc định"),
    ("Stage", "Sân khấu"),
    ("Vocals", "Vocal"),
    (
        "Open this concert in Studio to customize stage formation and outfits",
        "Mở buổi diễn này trong Phòng thu để tùy chỉnh sơ đồ sân khấu và trang phục",
    ),
    (
        "🎤 SYNCHRONIZED KARAOKE LYRICS",
        "🎤 LỜI BÀI HÁT KARAOKE ĐỒNG BỘ",
    ),
    (
        "Play this Winning Live performance to see synchronized lyrics.",
        "Phát buổi diễn Winning Live này để xem lời bài hát đồng bộ.",
    ),
    ("▶ Play Concert", "▶ Phát Buổi diễn"),
    ("⏸ Pause Concert", "⏸ Tạm dừng"),
    ("Decoding live audio...", "Đang giải mã âm thanh live..."),
    ("🎤 Solo Center", "🎤 Solo Center"),
    (
        "Set Center as exclusive main singer; mute all other slots",
        "Đặt vị trí Center hát chính duy nhất; tắt tiếng các vị trí còn lại",
    ),
    ("Auto (Score)", "Tự động (Kịch bản)"),
    ("Main", "Hát chính"),
    ("Extra", "Hát phụ"),
    ("Merge", "Hòa giọng"),
    ("★ Solo", "★ Solo"),
    (
        "Solo singer toggle (mutes other performers)",
        "Bật/tắt hát solo (tắt tiếng các ca sĩ khác)",
    ),
    ("🎤 SINGING", "🎤 ĐANG HÁT"),
    ("Winning Live Concert", "Buổi diễn Winning Live"),
    ("🔇 Oke", "🔇 Nhạc nền"),
    ("🔇 Vocals", "🔇 Giọng hát"),
    ("Auto Part", "Phân đoạn tự động"),
    ("Force Main", "Buộc hát chính"),
    ("Force Extra", "Buộc hát phụ"),
    ("Merge Vocals", "Hòa giọng"),
    ("Muted", "Đã tắt tiếng"),
    ("SOLO", "SOLO"),
    ("Performer volume: {}%", "Âm lượng ca sĩ: {}%"),
    ("Vocal volume: {}%", "Âm lượng vocal: {}%"),
    ("Master volume: {}%", "Âm lượng tổng: {}%"),
    ("⏳ Loading 3D ({})...", "⏳ Đang tải 3D ({})..."),
    ("Free Cam", "Camera Tự do"),
    ("Stage Cam", "Camera Sân khấu"),
    ("Auto Cam", "Camera Tự động"),
    ("FOV Cam", "Camera FOV"),
    ("Livestream Cam", "Camera Livestream"),
    ("Show 3D Concert Stage", "Hiển thị Sân khấu 3D"),
    (
        "Render the 3D concert platform, runway, and stadium video backdrop.",
        "Dựng sàn sân khấu 3D, đường băng biểu diễn và màn hình lớn khán đài.",
    ),
    (
        "Concert Visual Effects & Cyalume",
        "Hiệu ứng sân khấu & Biển Penlight",
    ),
    (
        "Render audience penlight (cyalume) sea and volumetric spotlight beams. Disable on low-end GPUs for higher frame rates.",
        "Dựng biển gậy phát sáng (cyalume) của khán giả và chùm đèn spotlight. Tắt trên GPU yếu để tăng khung hình.",
    ),
    ("Default Camera Mode", "Chế độ Camera mặc định"),
    (
        "Default camera behavior in the 3D concert stage viewport.",
        "Hành vi camera mặc định khi xem sân khấu concert 3D.",
    ),
    ("🏟 Stage", "🏟 Sân khấu"),
    (
        "Toggle 3D stage platform and video backdrop",
        "Bật/tắt sàn sân khấu 3D và màn hình video lớn",
    ),
    ("✨ FX", "✨ Hiệu ứng"),
    (
        "Toggle audience penlights and lighting effects",
        "Bật/tắt biển penlight khán giả và hiệu ứng ánh sáng",
    ),
    // Winning Live Viewer (Phase 9 — Screenshot capture, performance tuning & cache management)
    ("📸 Screenshot", "📸 Chụp ảnh"),
    (
        "Capture high-quality lossless PNG screenshot of the 3D stage",
        "Chụp ảnh màn hình sân khấu 3D chất lượng cao định dạng PNG",
    ),
    ("📂 Folder", "📂 Thư mục"),
    (
        "Open screenshots folder in Windows Explorer",
        "Mở thư mục ảnh chụp trong Windows Explorer",
    ),
    ("📂 Screenshots", "📂 Ảnh chụp"),
    ("Target Frame Rate", "Tốc độ khung hình mục tiêu"),
    (
        "Frame rate cap for the 3D concert viewport (lower to reduce GPU power and heat on laptops).",
        "Giới hạn tốc độ khung hình cho khung nhìn 3D (giảm để tiết kiệm pin và giảm nhiệt GPU trên laptop).",
    ),
    ("Live Screenshot Directory", "Thư mục lưu ảnh chụp Live"),
    (
        "Folder where 3D live stage screenshots are saved as lossless PNG images.",
        "Thư mục lưu các bức ảnh chụp màn hình sân khấu 3D dưới dạng tệp ảnh PNG.",
    ),
    (
        "Reset screenshot directory to default (exports/screenshots)",
        "Đặt lại thư mục lưu ảnh về mặc định (exports/screenshots)",
    ),
    (
        "Open screenshot directory in Windows Explorer",
        "Mở thư mục ảnh chụp trong Windows Explorer",
    ),
    ("Live Cache Management", "Quản lý bộ nhớ đệm Live"),
    (
        "Manage local 3D character models and live dance motion cache on disk (%APPDATA%\\UmaYu\\cache).",
        "Quản lý bộ nhớ đệm mô hình 3D và vũ đạo live trên ổ đĩa (%APPDATA%\\UmaYu\\cache).",
    ),
    (
        "Disk footprint: {} ({} files)",
        "Dung lượng chiếm dụng: {} ({} tệp)",
    ),
    ("🗑 Clear Live Cache", "🗑 Xóa bộ nhớ đệm Live"),
    (
        "Delete cached 3D character models and live dance motion clips to reclaim disk space",
        "Xóa bộ nhớ đệm mô hình nhân vật 3D và các đoạn vũ đạo để giải phóng dung lượng ổ đĩa",
    ),
    (
        "Cleared {} ({} files) of live cache",
        "Đã dọn dẹp {} ({} tệp) bộ nhớ đệm Live",
    ),
    ("⚠️ Low FPS ({:.0})", "⚠️ FPS thấp ({:.0})"),
    ("Dismiss performance hint", "Bỏ qua gợi ý hiệu năng"),
    // Live tab: Unity Live bridge.
    ("🟢 Unity Live connected", "🟢 Đã kết nối Unity Live"),
    ("Unity Live window closed.", "Cửa sổ Unity Live đã đóng."),
    (
        "🔴 Unity Live connection lost: {}",
        "🔴 Mất kết nối Unity Live: {}",
    ),
    (
        "🔴 Unity Live didn't respond: {}",
        "🔴 Unity Live không phản hồi: {}",
    ),
    ("Unity Live error {0}: {1}", "Lỗi Unity Live {0}: {1}"),
    ("🎬 Lite 2D", "🎬 Lite 2D"),
    ("▶ 3D Live", "▶ 3D Live"),
    (
        "Built-in 2D formation diagram and 3D viewport, with audio played by UmaYu",
        "Sơ đồ đội hình 2D và khung nhìn 3D tích hợp, âm thanh do UmaYu phát",
    ),
    (
        "Open the concert in the external UmaYuLive (Unity) window — it renders the stage and plays the song there",
        "Mở buổi diễn trong cửa sổ UmaYuLive (Unity) riêng — cửa sổ đó dựng sân khấu và phát bài hát",
    ),
    ("⚪ Not running", "⚪ Chưa chạy"),
    (
        "Press ▶ 3D Live to launch the Unity window",
        "Nhấn ▶ 3D Live để khởi động cửa sổ Unity",
    ),
    ("⏳ Starting Unity…", "⏳ Đang khởi động Unity…"),
    (
        "The Unity window is booting; this can take up to a minute",
        "Cửa sổ Unity đang khởi động, có thể mất tới một phút",
    ),
    ("🟢 Connected", "🟢 Đã kết nối"),
    (
        "Live #{} · {}s · {} members",
        "Live #{} · {}giây · {} thành viên",
    ),
    (
        "The Unity window is connected",
        "Cửa sổ Unity đã được kết nối",
    ),
    ("Close the Unity window", "Đóng cửa sổ Unity"),
    ("↻ Apply", "↻ Áp dụng"),
    (
        "Send the selected song and stage lineup to the Unity window (rebuilds the stage there)",
        "Gửi bài hát và đội hình hiện tại sang cửa sổ Unity (dựng lại sân khấu ở đó)",
    ),
    ("🔴 Disconnected", "🔴 Mất kết nối"),
    ("🔁 Retry", "🔁 Thử lại"),
    ("Start the Unity window again", "Khởi động lại cửa sổ Unity"),
    (
        "Unity Live executable is not configured. Set the path to UmaYuLive.exe in Settings → Game audio.",
        "Chưa cấu hình tệp thực thi Unity Live. Đặt đường dẫn UmaYuLive.exe trong Cài đặt → Âm thanh game.",
    ),
    (
        "Couldn't launch Unity Live: {}",
        "Không thể khởi động Unity Live: {}",
    ),
    (
        "The transport controls here play the song in the UmaYuLive window",
        "Cụm điều khiển tại đây phát bài hát trong cửa sổ UmaYuLive",
    ),
    (
        "The Unity window is still preparing the stage…",
        "Cửa sổ Unity vẫn đang dựng sân khấu…",
    ),
    (
        "The Unity Live window is not connected",
        "Cửa sổ Unity Live chưa được kết nối",
    ),
    // Live tab: Unity Live camera mode picker.
    ("🖱 Free", "🖱 Tự do"),
    ("🏟 Stage", "🏟 Sân khấu"),
    ("🎥 Auto", "🎥 Tự động"),
    ("🤳 Face Cam", "🤳 Cận mặt"),
    ("👁 FOV", "👁 FOV"),
    ("🎤 Livestream", "🎤 Livestream"),
    (
        "Free camera: drag inside the Unity window to orbit the stage, mouse wheel to zoom",
        "Camera tự do: kéo chuột trong cửa sổ Unity để xoay quanh sân khấu, lăn chuột để zoom",
    ),
    (
        "Free fly camera: WASD to move, mouse drag/Tab to look, Q/E for up/down, Shift for fast",
        "Camera bay tự do: WASD di chuyển, kéo chuột/Tab đổi hướng nhìn, Q/E lên/xuống, Shift tăng tốc",
    ),
    (
        "WASD: Move | Mouse: Look | Q/E: Up/Down | Shift: Fast",
        "WASD: Di chuyển | Chuột: Hướng nhìn | Q/E: Lên/Xuống | Shift: Tăng tốc",
    ),
    (
        "Fixed wide shot of the whole stage",
        "Góc máy cố định toàn cảnh sân khấu",
    ),
    (
        "The song's own camera timeline (close-ups, wide shots)",
        "Timeline camera của chính bài hát (cận cảnh, toàn cảnh)",
    ),
    (
        "Close-up camera facing the center umamusume",
        "Camera cận cảnh nhìn vào gương mặt nhân vật chính",
    ),
    (
        "First-person view from the center umamusume",
        "Góc nhìn thứ nhất từ mắt nhân vật chính nhìn ra sân khấu",
    ),
    (
        "Handheld livestream style camera moving around the stage",
        "Góc quay kiểu livestream cầm tay chuyển động quanh sân khấu",
    ),
    // Live tab: Unity Live facial-expression toggle.
    ("😊 Facial expressions", "😊 Biểu cảm"),
    (
        "Toggle facial animation and lipsync in the Unity window (off = neutral faces)",
        "Bật/tắt biểu cảm khuôn mặt và khẩu hình hát trong cửa sổ Unity (tắt = mặt trung tính)",
    ),
    // Live tab: Unity Live stage-FX toggles.
    ("🔦 Cyalume", "🔦 Cyalume"),
    (
        "Audience penlight wall changing colors with the song (off = penlights go dark)",
        "Biển penlight khán giả đổi màu theo bài hát (tắt = penlight tắt tối)",
    ),
    ("📺 Monitors", "📺 Màn hình"),
    (
        "Stage LED monitor screens following the song's monitor timeline (off = screens go still)",
        "Màn hình LED sân khấu phát timeline monitor của bài (tắt = màn hình đứng im)",
    ),
    ("⚡ Lasers", "⚡ Laser"),
    (
        "Stage laser show following the song's timeline (off = lasers go dark)",
        "Show laser sân khấu theo timeline bài hát (tắt = laser tắt)",
    ),
    ("💡 Stage lights", "💡 Đèn sân khấu"),
    (
        "Stage wash/blink spotlights following the song's timeline (off = plain stage lighting)",
        "Đèn wash/blink sân khấu theo timeline bài hát (tắt = sân khấu mất hiệu ứng đèn)",
    ),
    // Live tab: Unity Live screenshot controls.
    (
        "Capture high-quality lossless PNG screenshot from the Unity window",
        "Chụp ảnh màn hình PNG không nén chất lượng cao từ cửa sổ Unity",
    ),
    (
        "Screenshot resolution scale factor: {}x",
        "Hệ số phóng độ phân giải ảnh chụp: {}x",
    ),
    // Settings: Unity Live window.
    ("Unity Live window", "Cửa sổ Unity Live"),
    ("Unity Live executable", "Tệp thực thi Unity Live"),
    (
        "Path to the UmaYuLive.exe Unity build that renders Winning Live in an external window.",
        "Đường dẫn đến bản build UmaYuLive.exe dựng Winning Live trong một cửa sổ riêng.",
    ),
    (
        "e.g. C:\\...\\UmaYuLiveBuild\\UmaYuLive.exe",
        "vd. C:\\...\\UmaYuLiveBuild\\UmaYuLive.exe",
    ),
    (
        "Select the UmaYuLive executable",
        "Chọn tệp thực thi UmaYuLive",
    ),
    ("Unity Live port", "Cổng Unity Live"),
    (
        "Loopback TCP port UmaYu and the Unity window use to talk to each other.",
        "Cổng TCP loopback mà UmaYu và cửa sổ Unity dùng để liên lạc với nhau.",
    ),
    (
        "Spawn the Unity window when starting Unity Live; when off, UmaYu only attaches to an already running window.",
        "Tự mở cửa sổ Unity khi bật Unity Live; khi tắt, UmaYu chỉ kết nối vào cửa sổ đang chạy sẵn.",
    ),
    ("Test connection", "Kiểm tra kết nối"),
    (
        "Try connecting to a running UmaYuLive window on the configured port.",
        "Thử kết nối tới cửa sổ UmaYuLive đang chạy trên cổng đã cấu hình.",
    ),
    ("⚠ Not configured", "⚠ Chưa cấu hình"),
    ("⚠ File not found", "⚠ Không tìm thấy tệp"),
    ("✓ Found", "✓ Tìm thấy"),
    ("✓ Connected to Unity Live", "✓ Đã kết nối với Unity Live"),
    (
        "A live Unity session already owns the connection.",
        "Một phiên Unity Live đang giữ kết nối này.",
    ),
    ("🔎 Testing…", "🔎 Đang kiểm tra…"),
    (
        "Unity Live responded on port {}: {}",
        "Unity Live đã phản hồi trên cổng {}: {}",
    ),
    (
        "No Unity Live on port {}: {}",
        "Không có Unity Live trên cổng {}: {}",
    ),
    ("🔌 Test connection", "🔌 Kiểm tra kết nối"),
    (
        "Start the Unity window first, then test the IPC connection",
        "Khởi động cửa sổ Unity trước, rồi kiểm tra kết nối IPC",
    ),
    ("Window mode", "Chế độ cửa sổ"),
    (
        "Window display mode for the external UmaYuLive 3D window.",
        "Chế độ hiển thị cửa sổ cho cửa sổ 3D UmaYuLive.",
    ),
    ("🗔 Windowed", "🗔 Cửa sổ"),
    ("⬜ Borderless", "⬜ Cửa sổ không viền"),
    ("⛶ Fullscreen", "⛶ Toàn màn hình"),
    (
        "Standard window with title bar and borders",
        "Cửa sổ chuẩn có thanh tiêu đề và viền",
    ),
    (
        "Borderless window covering the full screen",
        "Cửa sổ không viền tràn màn hình",
    ),
    ("Exclusive full-screen display", "Toàn màn hình độc quyền"),
    // Live tab: Phase 10 Unity Live UX & error handling.
    (
        "Stop waiting and cancel Unity startup",
        "Dừng chờ và hủy khởi động Unity",
    ),
    (
        "Switch back to the built-in 2D/3D renderer",
        "Quay lại trình hiển thị 2D/3D tích hợp",
    ),
    ("▶ Launch", "▶ Khởi động"),
    (
        "Launch the Unity Live window now",
        "Khởi động cửa sổ Unity Live ngay",
    ),
    ("⚠️ Not configured", "⚠️ Chưa cấu hình"),
    (
        "Unity Live executable is not configured or not found on disk",
        "Tệp thực thi Unity Live chưa được cấu hình hoặc không tìm thấy trên đĩa",
    ),
    ("Unity Live is not configured", "Chưa cấu hình Unity Live"),
    (
        "To watch concerts in 3D with authentic stage lighting, dynamic camera timeline, and facial animations, set the path to UmaYuLive.exe (built from the Unity project).",
        "Để xem buổi diễn 3D với ánh sáng sân khấu, góc quay camera và biểu cảm khuôn mặt chân thực, hãy đặt đường dẫn tới UmaYuLive.exe (bản build từ dự án Unity).",
    ),
    ("📁 Select UmaYuLive.exe…", "📁 Chọn UmaYuLive.exe…"),
    ("⚙ Open Settings", "⚙ Mở Cài đặt"),
    ("🎬 Switch to Lite 2D mode", "🎬 Chuyển sang chế độ Lite 2D"),
    ("🎬 Switch to Lite 2D", "🎬 Chuyển sang Lite 2D"),
    (
        "Unity Live window disconnected",
        "Cửa sổ Unity Live đã ngắt kết nối",
    ),
    ("Reason: {}", "Lý do: {}"),
    (
        "Unity Live disconnected: {}",
        "Unity Live đã ngắt kết nối: {}",
    ),
    ("🔁 Reconnect / Restart", "🔁 Kết nối lại / Khởi động lại"),
    ("⚙ Check Settings", "⚙ Kiểm tra Cài đặt"),
    // Live tab: asset preflight card (Phase A4).
    ("📦 ASSETS", "📦 TÀI NGUYÊN"),
    ("All {} available", "Đủ {} tài nguyên"),
    ("{} missing", "Thiếu {}"),
    ("{}/{} resolved", "{}/{} khả dụng"),
    (
        "{} asset(s) referenced by this song are unavailable:",
        "{} tài nguyên bài hát tham chiếu không khả dụng:",
    ),
    ("{} (required by {})", "{} (cần cho {})"),
    ("{} — {}", "{} — {}"),
    (
        "not found in game asset catalog",
        "không có trong danh mục tài nguyên game",
    ),
    ("bundle not downloaded", "bundle chưa được tải"),
    (
        "bundle file missing on disk",
        "tệp bundle không có trên đĩa",
    ),
    ("required dependency missing", "thiếu tài nguyên phụ thuộc"),
    (
        "⚠️ {} asset(s) missing for song #{}",
        "⚠️ Thiếu {} tài nguyên cho bài hát #{}",
    ),
    // Live tab: livesettings hardening + manifest cross-check (Phase A5).
    (
        "⚠️ {} live settings warning(s) — see log for details",
        "⚠️ {} cảnh báo dữ liệu Live — xem log để biết chi tiết",
    ),
    (
        "⚠️ Live data mismatch for song #{} ({} issue(s))",
        "⚠️ Dữ liệu Live không khớp cho bài #{} ({} vấn đề)",
    ),
    (
        "Starting Unity Live window…",
        "Đang khởi động cửa sổ Unity Live…",
    ),
    (
        "The Unity process is booting and initializing the game database. On first run, this can take up to a minute.",
        "Tiến trình Unity đang khởi động và nạp cơ sở dữ liệu game. Trong lần chạy đầu tiên, quá trình này có thể mất tới một phút.",
    ),
    ("Unity Live 3D", "Unity Live 3D"),
    (
        "High-fidelity 3D concert playback via an external Unity window (fork of UmaViewer). Includes official dance motions, dynamic camera timelines, facial expressions, and stage lighting effects. Configure in Settings → Game audio.",
        "Phát buổi diễn 3D chất lượng cao qua cửa sổ Unity riêng (fork từ UmaViewer). Bao gồm vũ đạo chính thức, timeline góc quay camera, biểu cảm khuôn mặt và hiệu ứng ánh sáng sân khấu. Cấu hình trong Cài đặt → Âm thanh game.",
    ),
    ("Unity Live", "Unity Live"),
    (
        "External 3D concert renderer for Winning Live performances, featuring full dance choreography, camera timeline, lipsync, and stage effects.",
        "Trình dựng sân khấu 3D bên ngoài cho Winning Live, bao gồm đầy đủ vũ đạo, timeline camera, khẩu hình lipsync và hiệu ứng sân khấu.",
    ),
    (
        "Build the Unity project (fork of UmaViewer) into UmaYuLive.exe and select it here.",
        "Build dự án Unity (bản fork của UmaViewer) thành UmaYuLive.exe và chọn tệp tại đây.",
    ),
    // System tray (Plan1 Phase 1): tray menu, settings and the hide-to-tray toast.
    ("Show window", "Hiện cửa sổ"),
    ("Hide window", "Ẩn cửa sổ"),
    ("Next track", "Bài kế tiếp"),
    ("Quit", "Thoát"),
    ("System tray", "Khay hệ thống"),
    (
        "Show the UmaYu icon in the system tray",
        "Hiện biểu tượng UmaYu trong khay hệ thống",
    ),
    (
        "Show the UmaYu icon in the system tray: quick playback controls, and music keeps playing when the window is hidden.",
        "Hiện biểu tượng UmaYu trong khay hệ thống: điều khiển phát nhạc nhanh và nhạc vẫn phát khi cửa sổ bị ẩn.",
    ),
    ("When closing the window", "Khi đóng cửa sổ"),
    ("Ask every time", "Hỏi mỗi lần"),
    ("Hide to system tray", "Giấu xuống thanh taskbar"),
    ("Exit app completely", "Tắt hẳn ứng dụng"),
    (
        "The tray icon is off, so closing the window cannot hide UmaYu until it is turned on above.",
        "Biểu tượng khay đang tắt nên cửa sổ không thể ẩn xuống khay cho tới khi bật lại ở trên.",
    ),
    // Close confirmation modal (Plan1 Phase 4).
    ("⏻ Close UmaYu?", "⏻ Đóng UmaYu?"),
    (
        "What should the close button do? Exit UmaYu completely, or hide it to the system tray (taskbar notification area) so music and daily schedule notifications keep running.",
        "Nút đóng cửa sổ nên làm gì? Tắt hẳn UmaYu, hoặc giấu xuống khay hệ thống (vùng thông báo trên thanh taskbar) để nhạc và thông báo lịch hằng ngày vẫn chạy.",
    ),
    ("Just this once", "Chỉ lần này"),
    (
        "Always (remember my choice)",
        "Luôn luôn (ghi nhớ lựa chọn)",
    ),
    (
        "You can change this anytime in Settings → Appearance → System tray & Startup.",
        "Bạn có thể đổi lựa chọn này bất cứ lúc nào trong Cài đặt → Giao diện → Khay hệ thống & khởi động cùng Windows.",
    ),
    ("🔽 Hide to system tray", "🔽 Giấu xuống thanh taskbar"),
    ("✖ Exit app", "✖ Tắt hẳn ứng dụng"),
    (
        "UmaYu couldn't create the system tray icon, so the window stays open.",
        "UmaYu không tạo được biểu tượng khay hệ thống nên cửa sổ vẫn mở.",
    ),
    (
        "UmaYu still runs in the system tray; use its icon to bring the window back or to quit.",
        "UmaYu vẫn đang chạy trong khay hệ thống; dùng biểu tượng trên khay để mở lại cửa sổ hoặc thoát.",
    ),
    // Windows startup (Plan1 Phase 4): the Appearance toggle, its status lines, and the
    // cross-link from the daily notification block.
    (
        "System tray & Startup",
        "Khay hệ thống & khởi động cùng Windows",
    ),
    ("Windows startup", "Khởi động cùng Windows"),
    (
        "Open UmaYu hidden in the system tray when you sign in to Windows: the schedule keeps refreshing and the daily notification arrives without a window opening.",
        "Mở UmaYu ẩn trong khay hệ thống khi bạn đăng nhập Windows: lịch vẫn được làm mới và thông báo hằng ngày vẫn tới mà không mở cửa sổ.",
    ),
    (
        "Run in background when Windows starts",
        "Chạy nền khi Windows khởi động",
    ),
    (
        "Registers a per-user Windows startup entry (no administrator rights) that opens UmaYu in the tray at sign-in.",
        "Đăng ký một mục khởi động riêng cho user (không cần quyền administrator) để mở UmaYu trong khay khi đăng nhập.",
    ),
    (
        "UmaYu will open in the system tray when Windows starts.",
        "UmaYu sẽ mở trong khay hệ thống khi Windows khởi động.",
    ),
    (
        "UmaYu will no longer open when Windows starts.",
        "UmaYu sẽ không tự mở khi Windows khởi động nữa.",
    ),
    (
        "Couldn't update the Windows startup entry: {}",
        "Không cập nhật được mục khởi động của Windows: {}",
    ),
    ("Registered command: {}", "Lệnh đã đăng ký: {}"),
    ("No startup entry registered.", "Chưa có mục khởi động nào."),
    (
        "Disabled in Windows Startup Apps",
        "Đã bị tắt trong Windows Startup Apps",
    ),
    (
        "Windows is holding this entry off: turn UmaYu on in Settings → Apps → Startup, or switch it off and on here.",
        "Windows đang tắt mục này: bật UmaYu trong Settings → Apps → Startup, hoặc tắt rồi bật lại tại đây.",
    ),
    (
        "The tray icon stays visible, so UmaYu can be opened or quit while it runs without a window.",
        "Biểu tượng khay vẫn hiện để có thể mở hoặc thoát UmaYu khi nó chạy mà không có cửa sổ.",
    ),
    (
        "It is posted while UmaYu runs; Windows startup keeps that true after a restart.",
        "Thông báo chỉ được gửi khi UmaYu đang chạy; bật khởi động cùng Windows để nó vẫn tới sau khi khởi động lại máy.",
    ),
    ("Startup settings", "Cài đặt khởi động"),
    // Single-instance guard (Plan1 Phase 2): the second copy's message box and the toast of
    // the running copy whose window was brought back.
    (
        "UmaYu is already running — its window has been brought to the front.",
        "UmaYu đã đang chạy — cửa sổ của bản đang chạy đã được đưa lên trước.",
    ),
    (
        "UmaYu is already running (possibly hidden in the system tray).",
        "UmaYu đã đang chạy (có thể đang ẩn trong khay hệ thống).",
    ),
    (
        "UmaYu was already running — this window was brought back to the front.",
        "UmaYu đã đang chạy — cửa sổ này đã được đưa trở lại phía trước.",
    ),
    // Live tab: Winning Live song preview & inspector (Plan1 Phase 4).
    ("Preview (20s)", "Nghe thử (20s)"),
    ("▶ Preview (20s)", "▶ Nghe thử (20s)"),
    ("🎧 Previewing (20s)", "🎧 Đang nghe thử (20s)"),
    ("Previewing (20s)", "Đang nghe thử (20s)"),
    ("⏹ Stop Preview", "⏹ Dừng nghe thử"),
    ("▶ Play Full", "▶ Phát toàn bộ"),
    ("🎶 Playing Full Track", "🎶 Đang phát toàn bộ bài hát"),
    (
        "Instrumental track (oke) is missing. Download in-game data to preview this concert.",
        "Thiếu bản nhạc nền (oke). Hãy tải dữ liệu trong game để nghe thử buổi diễn này.",
    ),
    (
        "Select a concert track to inspect details and preview audio",
        "Chọn một bài hát concert để xem chi tiết và nghe thử",
    ),
    ("🎭 Open Studio", "🎭 Mở Studio"),
    (
        "{}/{} vocal tracks available",
        "{}/{} track giọng hát khả dụng",
    ),
    (
        "✓ Instrumental (oke) ready",
        "✓ Bản nhạc nền (oke) đã sẵn sàng",
    ),
    ("Default Outfit:", "Trang phục mặc định:"),
    ("Vocals:", "Giọng hát:"),
    ("Instrumental:", "Nhạc nền:"),
    // Live tab: Costume hover popup & inspector (Plan1 Phase 5).
    ("Selected Outfit Preview", "Xem trước trang phục đang chọn"),
    ("Costume Preview", "Xem trước trang phục"),
    ("Loading costume preview...", "Đang tải ảnh trang phục..."),
    ("No preview image available", "Không có ảnh xem trước"),
    ("★ Song Default", "★ Mặc định bài hát"),
    ("Signature", "Riêng nhân vật"),
    ("Common", "Dùng chung"),
    ("✅ 3D Model: Ready", "✅ Mô hình 3D: Sẵn sàng"),
    (
        "⏳ 3D Model: Missing (fallback)",
        "⏳ Mô hình 3D: Chưa tải (Fallback)",
    ),
    (
        "⏳ 3D Model: Checking...",
        "⏳ Mô hình 3D: Đang kiểm tra...",
    ),
    (
        "Selected Performer & Outfit Details",
        "Chi tiết nhân vật & trang phục đang chọn",
    ),
    (
        "Hover costume to view full preview",
        "Rê chuột vào trang phục để xem ảnh lớn",
    ),
    ("Hairstyle / Head Pair:", "Kiểu tóc / Đầu ghép nối:"),
    ("Sync with outfit", "Đồng bộ theo trang phục"),
    // Live tab: background-preload banners & 3D Live toolbar (Plan1 Phase 2).
    (
        "⏳ Preloading 3D Live data & models in background… The UmaYu Live window will open automatically when ready",
        "⏳ Đang nạp dữ liệu & model 3D Live ngầm... Cửa sổ UmaYu Live sẽ tự mở khi sẵn sàng",
    ),
    ("Preparing 3D Live stage…", "Chuẩn bị sân khấu Live 3D..."),
    // Live tab: silent auto-reconnect status after a transient socket failure while loading.
    (
        "🔄 Reconnecting to UmaYuLive…",
        "🔄 Đang kết nối lại UmaYuLive…",
    ),
    (
        "The socket dropped while the stage was loading; UmaYu is re-attaching to the running window without reloading the song",
        "Kết nối bị ngắt trong lúc sân khấu đang tải; UmaYu đang tự kết nối lại vào cửa sổ đang chạy mà không nạp lại bài hát",
    ),
    (
        "The Unity window is still loading the stage; UmaYu is re-attaching automatically and keeps your controls ready",
        "Cửa sổ Unity vẫn đang tải sân khấu; UmaYu tự động kết nối lại và giữ nguyên bộ điều khiển của bạn",
    ),
    (
        "Open the floating 3D Live control pop-up window",
        "Mở cửa sổ pop-up điều khiển độc lập nổi trên màn hình",
    ),
    ("⏹ Cancel", "⏹ Hủy"),
    ("🎤 Lyrics", "🎤 Lời hát"),
    ("🎤 Lyrics 3D", "🎤 Lời hát 3D"),
    (
        "Toggle 3D karaoke subtitle lyrics display on stage",
        "Bật / tắt phụ đề lời bài hát 3D trên sân khấu",
    ),
    ("FOV Dist", "Khoảng cách FOV"),
    ("FOV Dist:", "Khoảng cách FOV:"),
    (
        "Adjust FOV camera distance from face (0.25m – 2.00m)",
        "Chỉnh khoảng cách camera FOV từ mặt (0.25m – 2.00m)",
    ),
    ("Face Dist", "Khoảng cách cận mặt"),
    ("Face Dist:", "Khoảng cách cận mặt:"),
    (
        "Adjust Face Cam distance from face (0.25m – 2.00m)",
        "Chỉnh khoảng cách camera cận mặt (0.25m – 2.00m)",
    ),
    ("Limit rendering to 30 FPS", "Giới hạn 30 FPS"),
    ("Limit rendering to 60 FPS", "Mượt mà 60 FPS"),
    ("Limit rendering to 120 FPS", "Siêu mượt 120 FPS"),
    // Live 3D control pop-up window (Plan1 Phase 2).
    ("⏹ Close Live", "⏹ Đóng Live"),
    (
        "Stop the live session (the window X button also ends it)",
        "Dừng phiên live (nút X cửa sổ cũng kết thúc phiên)",
    ),
    ("↻ Lineup", "↻ Đội hình"),
    (
        "Re-sync the lineup and outfits to the 3D stage",
        "Đồng bộ lại đội hình và trang phục sang sân khấu 3D",
    ),
    ("📌 Pin", "📌 Ghim"),
    ("📌 Float", "📌 Nổi"),
    (
        "Keep the control window always on top of the screen",
        "Ghim cửa sổ điều khiển luôn nổi trên cùng màn hình",
    ),
    // Live 3D integrated dock: the pin latch keeps the dock revealed.
    ("📌 Auto", "📌 Tự ẩn"),
    (
        "Keep the dock on screen while you adjust colors and lyrics",
        "Ghim dock luôn hiển thị khi bạn chỉnh màu và lời hát",
    ),
    (
        "Let the dock auto-hide when the cursor leaves",
        "Cho dock tự ẩn khi rời chuột",
    ),
    (
        "Back to the start of the performance (0:00)",
        "Về đầu bài diễn (0:00)",
    ),
    ("Step back 1 second", "Tua lùi 1 giây"),
    ("Step forward 1 second", "Tua tới 1 giây"),
    ("🎥 CAMERA VIEWS", "🎥 GÓC QUAY CAMERA"),
    (
        "Director's automatic camera cuts",
        "Góc máy đạo diễn tự động",
    ),
    ("Free mouse orbit camera", "Chuột xoay tự do"),
    (
        "✨ STAGE EFFECTS & FACIAL EXPRESSIONS",
        "✨ HIỆU ỨNG SÂN KHẤU & BIỂU CẢM",
    ),
    (
        "Toggle facial animation and lipsync",
        "Bật / tắt cử động mặt và hát nhép",
    ),
    ("Frame rate:", "Tốc độ khung hình:"),
    (
        "Audience penlight wall changing colors with the song",
        "Khán đài đổi màu theo nhịp",
    ),
    ("Stage LED monitor screens", "Màn hình LED sân khấu"),
    ("Stage laser show", "Đèn laser hiệu ứng"),
    ("Main stage spotlight rig", "Dàn đèn spotlight chính"),
    (
        "Capture a high-quality PNG screenshot of the 3D stage",
        "Chụp ảnh màn hình sân khấu 3D độ nét cao (PNG)",
    ),
    ("Supersampling scale {}x", "Độ phân giải siêu mẫu {0}x"),
    ("🎨 COLOR FILTERS", "🎨 BỘ LỌC MÀU"),
    ("🎨 Color Filter", "🎨 Bộ lọc màu"),
    ("Default", "Mặc định"),
    ("Warm", "Ấm áp"),
    ("Cool", "Lạnh"),
    ("Vivid", "Rực rỡ"),
    ("Pastel", "Dịu nhẹ"),
    ("B&W", "Đen trắng"),
    ("Sepia", "Hoài cổ"),
    ("Default color filter", "Bộ lọc màu mặc định"),
    ("Warm color filter", "Bộ lọc màu ấm áp"),
    ("Cool color filter", "Bộ lọc màu lạnh"),
    ("Vivid color filter", "Bộ lọc màu rực rỡ"),
    ("Pastel color filter", "Bộ lọc màu pastel dịu nhẹ"),
    ("Black and white color filter", "Bộ lọc màu đen trắng"),
    ("Sepia vintage color filter", "Bộ lọc màu hoài cổ sepia"),
    ("Cinematic color filter", "Bộ lọc màu điện ảnh"),
    ("Cinematic", "Điện ảnh"),
    ("Default natural colors", "Màu sắc tự nhiên mặc định"),
    ("Warm and sunny tone", "Tông màu ấm áp, tươi tắn"),
    (
        "Cool and cinematic blue tone",
        "Tông màu lạnh, phong cách điện ảnh",
    ),
    (
        "Vibrant and punchy contrast",
        "Màu sắc rực rỡ, tương phản sống động",
    ),
    ("Soft and dreamy pastel tone", "Tông màu dịu nhẹ, mộng mơ"),
    ("Classic monochrome black and white", "Đen trắng cổ điển"),
    (
        "Nostalgic vintage sepia tone",
        "Tông màu hoài cổ nhuốm thời gian",
    ),
    (
        "Teal & orange cinematic tone with subtle vignette",
        "Tông màu điện ảnh teal & orange với viền tối nhẹ",
    ),
    // Live 3D brightness slider (Plan1 Phase 2).
    ("🎨 COLOR & BRIGHTNESS", "🎨 MÀU & ĐỘ SÁNG"),
    ("🔆 Brightness", "🔆 Độ sáng"),
    (
        "Live 3D brightness offset in EV, layered on top of the color filter (-1.0 EV – +1.0 EV)",
        "Độ sáng Live 3D theo EV, cộng chồng lên bộ lọc màu (-1.0 EV – +1.0 EV)",
    ),
    ("Reset brightness to 0 EV", "Đặt lại độ sáng về 0 EV"),
    // Live 3D color adjustments (Plan1 Phase 3).
    ("🌈 Saturation", "🌈 Độ bão hòa"),
    (
        "Color saturation offset (-100 – +100)",
        "Độ bão hòa màu sắc toàn cảnh (-100 – +100)",
    ),
    ("Reset saturation to 0", "Đặt lại độ bão hòa về 0"),
    ("✨ Glow (Bloom)", "✨ Lóe sáng (Bloom)"),
    (
        "Overall glow/bloom intensity multiplier (0% – 200%)",
        "Hệ số cường độ lóe sáng chung (0% – 200%)",
    ),
    ("Reset glow to 100%", "Đặt lại lóe sáng về 100%"),
    ("🎨 Color depth", "🎨 Độ đậm nhạt"),
    (
        "Scene color depth and contrast offset (-100 – +100)",
        "Độ tương phản và đậm nhạt màu sắc (-100 – +100)",
    ),
    ("Reset color depth to 0", "Đặt lại độ đậm nhạt về 0"),
    // Live 3D anti-aliasing, lighting and the five-cell dock grid (Plan1 v11 Phase 3).
    ("🎥 CAMERA & FX", "🎥 CAMERA & HIỆU ỨNG"),
    ("🎨 COLOR & TONE", "🎨 MÀU & TÔNG"),
    ("🛡 ANTI-ALIASING", "🛡 KHỬ RĂNG CƯA"),
    ("✨ LIGHTING & FX", "✨ ÁNH SÁNG & HIỆU ỨNG"),
    ("🖥 DISPLAY & CAPTURE", "🖥 HIỂN THỊ & CHỤP ẢNH"),
    (
        "✨ REFLECTIONS & LIGHTING (URP)",
        "✨ PHẢN CHIẾU & ÁNH SÁNG (URP)",
    ),
    ("Free", "Tự do"),
    ("Face", "Cận mặt"),
    ("FOV", "FOV"),
    ("Camera:", "Camera:"),
    ("Window:", "Cửa sổ:"),
    ("Planar Reflection", "Planar Reflection"),
    ("SSAO / Contact", "SSAO / Tiếp xúc"),
    (
        "Hardware multisampling: the sharpest, most expensive anti-aliasing",
        "Khử răng cưa bằng phần cứng: sắc nét nhất nhưng tốn tài nguyên nhất",
    ),
    (
        "Morphological anti-aliasing: smooths thin anime outlines and hair edges (0% – 100%)",
        "Khử răng cưa hình thái: làm mượt viền mảnh và tóc kiểu anime (0% – 100%)",
    ),
    (
        "Fast subpixel anti-aliasing: removes the residual shimmer left by MSAA (0% – 100%)",
        "Khử răng cưa nhanh theo điểm ảnh phụ: xoá nhấp nháy còn lại sau MSAA (0% – 100%)",
    ),
    (
        "Mirrors characters and stage lights onto the stage floor (0% – 100%)",
        "Phản chiếu nhân vật và đèn sân khấu xuống sàn diễn (0% – 100%)",
    ),
    (
        "Screen-space indirect light bounced from stage lights and LED screens (0% – 100%)",
        "Ánh sáng gián tiếp trong không gian màn hình, hắt từ đèn sân khấu và màn LED (0% – 100%)",
    ),
    (
        "Ambient occlusion and short-range contact shadows (0% – 100%)",
        "Bóng tối góc cạnh và bóng tiếp xúc tầm ngắn (0% – 100%)",
    ),
    (
        "Reset to the calibrated default strength",
        "Đặt lại về cường độ mặc định",
    ),
    (
        "SMAA and FXAA stack with MSAA and stay OFF by default, so the JP rendering is unchanged until you switch them on.",
        "SMAA và FXAA chạy chồng lên MSAA và mặc định TẮT, nên hình ảnh JP giữ nguyên cho tới khi bạn bật chúng.",
    ),
    (
        "All three are OFF by default and only affect the Live 3D camera, never Race 3D or the monitor cameras.",
        "Cả ba mặc định TẮT và chỉ ảnh hưởng camera Live 3D, không bao giờ tác động Race 3D hay camera màn hình LED.",
    ),
    // Live 3D compact toolbar (Plan1 Phase 4).
    ("UmaYu Live", "UmaYu Live"),
    ("⏳ Loading…", "⏳ Đang nạp…"),
    (
        "Show or hide the Live 3D control window",
        "Ẩn / hiện cửa sổ điều khiển Live 3D",
    ),
    (
        "Show or hide the Live DevTools window",
        "Ẩn / hiện cửa sổ Live DevTools",
    ),
    // Live DevTools pop-up plug-in (Plan1 Phase 1).
    ("UmaYu Live DevTools", "UmaYu Live DevTools"),
    (
        "Keep the DevTools window always on top of the screen",
        "Ghim cửa sổ DevTools luôn nổi trên cùng màn hình",
    ),
    (
        "🔧 Developer tools — for research purposes only, use with care",
        "🔧 Công cụ nhà phát triển — chỉ dùng cho mục đích nghiên cứu, hãy cẩn thận khi dùng",
    ),
    ("📦 OBJECTS", "📦 VẬT THỂ"),
    ("⏱ VISIBILITY", "⏱ HIỂN THỊ"),
    ("🦴 XRAY & SKELETON", "🦴 XRAY & KHUNG XƯƠNG"),
    ("👁 Xray", "👁 X-quang"),
    ("🦴 Skeleton", "🦴 Khung xương"),
    (
        "See through characters, props and the stage (tinted by object kind)",
        "Nhìn xuyên nhân vật, đạo cụ và sân khấu (đổi màu theo loại vật thể)",
    ),
    (
        "Draw the bone frames of characters and boned props over the running live",
        "Vẽ khung xương của nhân vật và đạo cụ có xương đè lên buổi live đang chạy",
    ),
    // Live DevTools Post-Film toggle (Plan1 Phase 2).
    ("🎞 POST-FILM", "🎞 HẬU KỲ PHIM"),
    (
        "🎞 Post-Film Color / Vignette",
        "🎞 Màu phim / Vignette hậu kỳ",
    ),
    ("On", "Bật"),
    (
        "Toggle the authored post-film colour/vignette overlay (CUTT postFilm*Keys) on the running live",
        "Bật/tắt lớp phủ màu phim / vignette do dữ liệu CUTT (postFilm*Keys) tác giả, phủ lên buổi live đang chạy",
    ),
    (
        "Disabled by default to prevent random circle artifacts in Live 3D.",
        "Mặc định tắt để tránh lỗi vòng tròn ngẫu nhiên trong Live 3D.",
    ),
    ("Open the Live DevTools popup", "Mở pop-up Live DevTools"),
    // Live 3D control dock (Plan1 đợt 5, Phase 1).
    ("Live control dock", "Dock điều khiển Live"),
    (
        "Show the Live 3D controls as a dock that slides up from the bottom edge of the Unity window on hover, or as the floating pop-up + toolbar windows like before.",
        "Hiển thị bộ điều khiển Live 3D dạng dock trượt lên từ đáy cửa sổ Unity khi rê chuột, hoặc dạng cửa sổ pop-up + thanh công cụ trôi nổi như trước.",
    ),
    ("Dock (integrated)", "Tích hợp (dock)"),
    ("Spawn Unity automatically", "Tự khởi chạy Unity"),
    ("Pop-up (floating)", "Tách rời (pop-up)"),
    (
        "The controls hug the bottom edge of the Unity window and auto-hide like a video player's bar",
        "Bộ điều khiển bám sát đáy cửa sổ Unity và tự ẩn như thanh điều khiển trình phát video",
    ),
    (
        "The floating Live 3D control pop-up and compact toolbar windows, like before",
        "Cửa sổ pop-up điều khiển Live 3D và thanh công cụ compact trôi nổi như trước",
    ),
    // Settings: Race 3D start timing (Plan1 Phase 7D).
    ("Race 3D start", "Bắt đầu Race 3D"),
    (
        "When a Race 3D run sends the start command to the Unity window: after the pre-race moment on the gate has finished, or only when you press Play.",
        "Khi nào một lượt Race 3D gửi lệnh bắt đầu cho cửa sổ Unity: sau khi màn chào sân ở cổng xuất phát chạy xong, hoặc chỉ khi bạn bấm Play.",
    ),
    (
        "Automatic after the pre-race moment",
        "Tự động sau màn chào sân",
    ),
    (
        "The entry board and its countdown play out, then the race starts on its own",
        "Bảng danh sách xuất phát và đồng hồ đếm ngược chạy hết, rồi trận đua tự bắt đầu",
    ),
    ("Wait for Play", "Chờ bấm Play"),
    (
        "Every trace loads first and the pre-race moment stays up until you press Play",
        "Mọi trace được nạp trước và màn chào sân giữ nguyên cho tới khi bạn bấm Play",
    ),
    // Race sim: the 2D/3D Run popup (Plan1 Phase 8A).
    ("How should this race run?", "Chạy trận đua này thế nào?"),
    (
        "2D shows the numbers in this window. 3D opens UmaYuLive and replays the very same race on the course.",
        "2D hiện các con số ngay trong cửa sổ này. 3D mở UmaYuLive và diễn lại đúng trận đua đó trên đường chạy.",
    ),
    ("2D (in-app)", "2D (trong app)"),
    (
        "Simulate in this window, exactly as before, with no extra process",
        "Mô phỏng ngay trong cửa sổ này như trước, không mở thêm tiến trình",
    ),
    ("3D (UmaYuLive)", "3D (UmaYuLive)"),
    (
        "Open UmaYuLive on the race port and replay this race in 3D, {} umas on the course",
        "Mở UmaYuLive trên cổng đua và diễn lại trận đua ở chế độ 3D, {} uma trên đường chạy",
    ),
    ("Field size", "Số uma"),
    (
        "Uma 1 vs Uma 2, like the race you set up.",
        "Uma 1 đấu Uma 2, đúng như trận bạn đã thiết lập.",
    ),
    (
        "Uma 1 and Uma 2, plus {} generated rivals.",
        "Uma 1 và Uma 2, thêm {} đối thủ được tạo tự động.",
    ),
    ("Pre-race", "Màn chào sân"),
    ("Entry board", "Bảng xuất phát"),
    (
        "List the field on the entry board, then the gate",
        "Liệt kê đội hình trên bảng xuất phát rồi tới cổng",
    ),
    ("Paddock", "Khu paddock"),
    (
        "The paddock view when this install has one; it falls back to the entry board and says so",
        "Khung paddock nếu bản cài này có; không có thì lùi về bảng xuất phát và báo rõ",
    ),
    (
        "3D opens a second UmaYuLive window, so it uses more memory than 2D.",
        "3D mở thêm một cửa sổ UmaYuLive nên tốn bộ nhớ hơn 2D.",
    ),
    ("✖ Close", "✖ Đóng"),
    (
        "The simulator data is missing. Run the knowledge update first.",
        "Thiếu dữ liệu mô phỏng. Hãy chạy cập nhật knowledge trước.",
    ),
    (
        "Pick an outfit for Uma 1 and Uma 2 first.",
        "Hãy chọn trang phục cho Uma 1 và Uma 2 trước.",
    ),
    (
        "Set the UmaYuLive executable in Settings → Game audio to race in 3D.",
        "Hãy đặt đường dẫn UmaYuLive.exe trong Cài đặt → Game audio để đua ở chế độ 3D.",
    ),
    (
        "UmaYuLive.exe was not found at {}",
        "Không tìm thấy UmaYuLive.exe tại {}",
    ),
    (
        "Point the game data path at your Umamusume install to race in 3D.",
        "Hãy trỏ đường dẫn dữ liệu game tới bản cài Umamusume để đua ở chế độ 3D.",
    ),
    (
        "A 3D race is already running. Close it before starting another.",
        "Đang có một trận 3D chạy. Hãy đóng nó trước khi mở trận khác.",
    ),
    (
        "The Race 3D port matches the Live port ({}). Give Race 3D its own port.",
        "Cổng Race 3D trùng cổng Live ({}). Hãy đặt cổng riêng cho Race 3D.",
    ),
    (
        "Could not build a {} uma field for this course.",
        "Không dựng được đội hình {} uma cho đường chạy này.",
    ),
    (
        "Race 3D could not start: {}",
        "Không khởi động được Race 3D: {}",
    ),
    ("Racing in 3D…", "Đang đua 3D…"),
    ("Stop the 3D race", "Dừng trận 3D"),
    ("Launching UmaYuLive…", "Đang khởi chạy UmaYuLive…"),
    ("Loading course & models…", "Đang nạp đường đua & model…"),
    (
        "Waiting for the UmaYuLive window…",
        "Đang chờ cửa sổ UmaYuLive…",
    ),
    (
        "The 3D race could not start",
        "Không thể bắt đầu trận đua 3D",
    ),
    ("✖ Dismiss", "✖ Bỏ qua"),
    ("✖ Stop", "✖ Dừng"),
    (
        "The 3D race stopped unexpectedly.",
        "Trận 3D dừng bất thường.",
    ),
    ("Left out: {}", "Bỏ qua: {}"),
    // Settings: Race 3D defaults (Plan1 Phase 8A).
    ("Race 3D choice at Run", "Chọn 2D/3D khi Run"),
    (
        "Ask 2D or 3D every time you press Run in Race sim, instead of always simulating in this window.",
        "Hỏi chọn 2D hay 3D mỗi lần bấm Run trong Race sim, thay vì luôn mô phỏng trong cửa sổ này.",
    ),
    ("Ask 2D or 3D at Run", "Hỏi 2D hay 3D khi Run"),
    (
        "When off, Run always simulates in this window and Race 3D is only reachable from the simulator's own setup",
        "Khi tắt, Run luôn mô phỏng trong cửa sổ này và Race 3D chỉ còn mở được từ phần thiết lập của bộ mô phỏng",
    ),
    ("Race 3D field size", "Số uma của Race 3D"),
    (
        "How many umas line up in the 3D race: the two Race sim umas, plus generated rivals. The Run popup starts from this value.",
        "Số uma xếp hàng trong trận 3D: hai uma của Race sim cộng các đối thủ được tạo. Hộp thoại Run lấy giá trị này làm mặc định.",
    ),
    ("Uma 1 vs Uma 2", "Uma 1 đấu Uma 2"),
    ("2 umas + {} rivals", "2 uma + {} đối thủ"),
    ("Race 3D pre-race", "Màn chào sân của Race 3D"),
    (
        "The pre-race moment shown before the gate: the entry board, or the paddock when this install has one.",
        "Màn chào sân hiện trước cổng xuất phát: bảng xuất phát, hoặc paddock nếu bản cài này có.",
    ),
    (
        "Race 3D course intro",
        "Màn giới thiệu đường chạy của Race 3D",
    ),
    (
        "The opening flyover shown before the gate: the game's own title camera, or nothing at all.",
        "Cảnh bay mở đầu trước cổng xuất phát: máy quay tiêu đề của game, hoặc không có gì.",
    ),
    ("Course camera", "Máy quay đường chạy"),
    (
        "Fly over the course with the game's own title camera, or a procedural aerial sweep when this install has no clip",
        "Bay qua đường chạy bằng máy quay tiêu đề của game, hoặc một cú bay trên không dựng sẵn nếu bản cài này không có clip",
    ),
    ("No intro", "Không giới thiệu"),
    (
        "Skip the flyover and go straight from the entry board to the gate",
        "Bỏ qua cảnh bay và đi thẳng từ bảng xuất phát tới cổng",
    ),
    // Race sim: the Race 3D control strip (Plan1 Phase 8B).
    ("Race 3D — {} umas, {} m", "Race 3D — {} uma, {} m"),
    ("{} umas", "{} uma"),
    ("Idle", "Chờ"),
    ("Launching", "Đang mở"),
    ("Loading", "Đang nạp"),
    ("Intro", "Giới thiệu"),
    ("On the gate", "Ở cổng xuất phát"),
    ("Celebration", "Ăn mừng"),
    ("Loading the field", "Đang nạp đội hình"),
    ("Racing", "Đang đua"),
    ("Finished", "Đã về đích"),
    ("Closed", "Đã đóng"),
    ("Failed", "Lỗi"),
    ("Start the race", "Bắt đầu trận đua"),
    (
        "Skip intro and start race",
        "Bỏ qua giới thiệu và bắt đầu đua",
    ),
    ("Replay the race from the gate", "Đua lại từ vạch xuất phát"),
    ("Result board", "Bảng kết quả"),
    ("Result board open", "Đang mở bảng kết quả"),
    ("Result board hidden", "Bảng kết quả đang ẩn"),
    ("Hide the result board", "Ẩn bảng kết quả"),
    ("Show the result board", "Hiện bảng kết quả"),
    (
        "Unity refused the pause command",
        "Unity từ chối lệnh tạm dừng",
    ),
    (
        "Unity refused the resume command",
        "Unity từ chối lệnh tiếp tục",
    ),
    (
        "Unity refused the replay command",
        "Unity từ chối lệnh phát lại",
    ),
    (
        "Unity refused the result board command",
        "Unity từ chối lệnh ẩn/hiện bảng kết quả",
    ),
    ("Winner on the track", "Người thắng trên đường chạy"),
    ("Winner celebration", "Người thắng đang ăn mừng"),
    ("Race in progress", "Trận đua đang diễn ra"),
    ("Lined up on the gate", "Đã xếp hàng ở cổng xuất phát"),
    ("intro: {}", "giới thiệu: {}"),
    ("Back to the start of the race", "Về vạch xuất phát"),
    (
        "Follow the authored camera direction",
        "Theo đúng hướng máy quay của game",
    ),
    (
        "Follow the leading uma from behind",
        "Bám theo uma dẫn đầu từ phía sau",
    ),
    (
        "The whole field in one shot",
        "Cả đội hình trong một khung hình",
    ),
    (
        "A free camera you move yourself",
        "Máy quay tự do, bạn tự di chuyển",
    ),
    ("Chase", "Bám đuổi"),
    ("Wide", "Toàn cảnh"),
    ("Real time", "Thời gian thực"),
    ("Playback speed", "Tốc độ phát"),
    ("Mute the race music", "Tắt nhạc trận đua"),
    ("Turn the race music back on", "Bật lại nhạc trận đua"),
    ("Preparing the race", "Đang chuẩn bị trận đua"),
    ("{}/{} traces", "{}/{} trace"),
    ("{}/{} finished", "{}/{} đã về đích"),
    ("pre-race: {}", "chào sân: {}"),
    ("⚠ {} missing", "⚠ thiếu {}"),
    ("Race 3D stopped: {}", "Race 3D đã dừng: {}"),
    (
        "The race starts on its own after the pre-race moment",
        "Trận đua tự bắt đầu sau màn chào sân",
    ),
    ("Waiting for Play", "Đang chờ bấm Play"),
    (
        "Waiting for the pre-race moment",
        "Đang chờ màn chào sân chạy xong",
    ),
    (
        "started without the pre-race moment ({})",
        "đã bắt đầu mà bỏ qua màn chào sân ({})",
    ),
    ("The 3D race is still running", "Trận đua 3D vẫn đang chạy"),
    (
        "It plays on in its own UmaYuLive window and you can steer it from the Race 3D controls. Stop it now?",
        "Trận đua tiếp tục trong cửa sổ UmaYuLive riêng và bạn điều khiển được từ bộ điều khiển Race 3D. Dừng ngay bây giờ?",
    ),
    ("Keep racing", "Tiếp tục đua"),
    ("Stop the race", "Dừng trận đua"),
    ("Live DevTools warning", "Cảnh báo Live DevTools"),
    (
        "This feature is for research purposes only and may break the app or game files. Please be careful when using it.",
        "Tính năng chỉ dùng cho mục đích nghiên cứu và có thể làm hỏng app hoặc file game, hãy cẩn thận khi dùng.",
    ),
    ("I understand the risk — Enable", "Tôi hiểu rủi ro — Bật"),
    ("Enable Live DevTools", "Bật Live DevTools"),
    (
        "Shows a floating developer popup while Live 3D is running",
        "Hiện pop-up công cụ nhà phát triển nổi trong lúc Live 3D đang chạy",
    ),
    // Live DevTools object inventory + thumbnails (Plan1 Phase 2).
    ("Prop", "Đạo cụ"),
    ("Chara", "Nhân vật"),
    (
        "Re-scan the objects of the currently loaded live song",
        "Quét lại các vật thể của bài Live đang phát",
    ),
    (
        "Start Live 3D to scan the song's objects",
        "Chạy Live 3D để quét vật thể của bài hát",
    ),
    ("⏳ Scanning objects…", "⏳ Đang quét vật thể…"),
    ("Visible on stage right now", "Đang hiện trên sân khấu"),
    ("Hidden on stage right now", "Đang ẩn trên sân khấu"),
    // Live DevTools visibility editor + runtime overrides (Plan1 Phase 3).
    (
        "Select {0} for visibility editing",
        "Chọn {0} để sửa khung hiển thị",
    ),
    (
        "Select an object in 📦 Objects to edit its visibility windows",
        "Chọn một vật thể trong 📦 Vật thể để sửa khung hiển thị",
    ),
    ("Force", "Ép"),
    ("🟢 Always on", "🟢 Luôn hiện"),
    ("⚫ Always off", "⚫ Luôn ẩn"),
    ("✖ Per windows", "✖ Theo khung"),
    (
        "Force visible the whole song",
        "Ép hiện trong toàn bộ bài hát",
    ),
    ("Force hidden the whole song", "Ép ẩn trong toàn bộ bài hát"),
    (
        "Show only inside the visibility windows below",
        "Chỉ hiện trong các khung thời gian bên dưới",
    ),
    ("Visibility windows (seconds)", "Khung hiển thị (giây)"),
    (
        "Start time in seconds (frame {0})",
        "Thời điểm bắt đầu (giây) — khung {0}",
    ),
    (
        "End time in seconds (frame {0})",
        "Thời điểm kết thúc (giây) — khung {0}",
    ),
    ("Remove this visibility window", "Xóa khung hiển thị này"),
    ("➕ Add window", "➕ Thêm khung"),
    ("Add a visibility window", "Thêm một khung hiển thị"),
    ("💾 Save", "💾 Lưu"),
    (
        "Apply now to the running live and re-apply automatically the next time this song loads",
        "Áp dụng ngay vào phiên Live đang chạy và tự áp dụng cho các lần live sau của bài này",
    ),
    (
        "Remove the override of this object and return to the authored windows",
        "Xóa override của vật thể này và trả về khung authored của bài",
    ),
    ("🧹 Clear song", "🧹 Xóa bài này"),
    (
        "Remove every override of this song",
        "Xóa mọi override của bài hát này",
    ),
    // MSAA customization (Plan1 Phase 5).
    ("MSAA:", "MSAA:"),
    ("MSAA (anti-aliasing)", "MSAA (chống răng cưa)"),
    // Dock render-rate labels (Plan1 Phase 8).
    ("FPS", "FPS"),
    ("{} FPS", "{} FPS"),
    (
        "Anti-aliasing level of the Live 3D window; set here for the next Live 3D and changeable in real time while it runs.",
        "Mức khử răng cưa của cửa sổ Live 3D; đặt ở đây cho lần Live 3D kế tiếp và đổi được trực tiếp trong lúc Live.",
    ),
    ("No anti-aliasing", "Không khử răng cưa"),
    ("2x multisampling", "Đa mẫu 2x"),
    ("4x multisampling (default)", "Đa mẫu 4x (mặc định)"),
    ("8x multisampling", "Đa mẫu 8x"),
    (
        "16x multisampling (Unity URP clamps it to 8x)",
        "Đa mẫu 16x (Unity URP tự hạ về 8x)",
    ),
    // One-click bug report (Plan1 Phase B6).
    ("📋 BUG REPORT", "📋 BÁO CÁO LỖI"),
    ("📋 Bug report", "📋 Báo cáo lỗi"),
    (
        "Write the recent trace, the live state and the object inventory to a report file, then open the reports folder",
        "Ghi trace gần đây, trạng thái Live và danh sách vật thể ra file báo cáo, rồi mở thư mục báo cáo",
    ),
    ("📁 Folder", "📁 Thư mục"),
    (
        "Open the reports folder in Explorer",
        "Mở thư mục báo cáo trong Windows Explorer",
    ),
    ("📋 Bug report saved: {}", "📋 Đã lưu báo cáo lỗi: {}"),
    // Verified 3D Live songs (Plan1 Phase 3).
    ("✓ Verified", "✓ Chuẩn 3D"),
    (
        "This song has an accepted baseline and no open 3D Live bug.",
        "Bài hát này có baseline đã được duyệt và không còn lỗi 3D Live nào đang mở.",
    ),
    // Runtime certification badge (Plan1 Phase C4).
    ("◐ Partial", "◐ Một phần"),
    (
        "This song is partially certified: its regression checkpoints pass, but known issues remain.",
        "Bài hát này mới được chứng nhận một phần: các mốc hồi quy đều đạt, nhưng vẫn còn vấn đề đã biết.",
    ),
    ("Known issues: {}", "Vấn đề đã biết: {}"),
    (
        "Baseline {} · {} checkpoints · data {}",
        "Baseline {} · {} mốc · dữ liệu {}",
    ),
    // Settings export directory folder picker (Plan1 Phase 2).
    ("Select Export Directory", "Chọn thư mục xuất WAV"),
    (
        "Select WAV export directory via folder picker",
        "Chọn thư mục xuất âm thanh WAV bằng cửa sổ chọn thư mục",
    ),
    // Live 3D Resolution customization (Plan1 Phase 5) & Dock parity (Plan1 Phase 6).
    ("Resolution", "Độ phân giải"),
    ("Resolution:", "Độ phân giải:"),
    ("Auto", "Tự động"),
    (
        "Render resolution for the external UmaYuLive 3D window. Auto uses native monitor size in Borderless/Fullscreen and 1280×720 in Windowed.",
        "Độ phân giải render cho cửa sổ 3D UmaYuLive. Tự động dùng độ phân giải gốc của màn hình ở Không viền/Toàn màn hình và 1280×720 ở Cửa sổ.",
    ),
    (
        "Change the Live 3D window render resolution",
        "Đổi độ phân giải render của cửa sổ Live 3D",
    ),
    ("✨ Glow", "✨ Lóe sáng"),
    ("🎨 Depth", "🎨 Độ đậm"),
    ("Starting", "Đang khởi động"),
    ("Window mode:", "Chế độ cửa sổ:"),
    // Live playback shortcuts (Plan1 Phase 6): Settings & Help reference, toasts and mute labels.
    ("App navigation", "Điều hướng ứng dụng"),
    ("Live playback", "Phát Live"),
    ("Live 3D free camera", "Camera tự do Live 3D"),
    ("Play / Pause Live", "Phát / Tạm dừng Live"),
    ("Jump to minute 1:00 – 9:00", "Nhảy tới phút 1:00 – 9:00"),
    ("Jump to the start (0:00)", "Nhảy về đầu bài (0:00)"),
    (
        "Seek -5 s / +5 s (Shift: -1 s / +1 s)",
        "Tua -5 s / +5 s (Shift: -1 s / +1 s)",
    ),
    (
        "Mute / unmute the live audio",
        "Tắt / bật tiếng âm thanh Live",
    ),
    ("Toggle the lyrics overlay", "Bật / tắt lớp phủ lời bài hát"),
    (
        "Cycle the 3D camera presets",
        "Xoay vòng các preset camera 3D",
    ),
    (
        "Toggle borderless fullscreen / windowed",
        "Chuyển giữa toàn màn hình không viền và chế độ cửa sổ",
    ),
    (
        "Capture a Live 3D screenshot (PNG)",
        "Chụp ảnh màn hình Live 3D (PNG)",
    ),
    (
        "Move, roll, up/down, fast move and look around",
        "Di chuyển, xoay nghiêng, lên/xuống, di chuyển nhanh và nhìn quanh",
    ),
    (
        "Every shortcut the app and the Live 3D player understand.",
        "Mọi phím tắt mà ứng dụng và trình phát Live 3D hiểu.",
    ),
    (
        "Bare keys only, and never while typing in a text box. In free camera mode Space and the arrow keys belong to the camera, so playback seeking is paused.",
        "Chỉ dùng phím trơn và không bao giờ khi đang gõ trong ô văn bản. Ở chế độ camera tự do, phím Space và các phím mũi tên thuộc về camera nên việc tua khi phát bị tạm dừng.",
    ),
    (
        "Playback keys work while either the UmaYu window or the Live 3D window has focus; the two stay in sync.",
        "Các phím phát vẫn hoạt động khi cửa sổ UmaYu hoặc cửa sổ Live 3D đang được chọn; cả hai luôn đồng bộ với nhau.",
    ),
    ("🔊 Mute", "🔊 Tắt tiếng"),
    ("🔇 Unmute", "🔇 Bật tiếng"),
    ("Live audio muted", "Đã tắt tiếng âm thanh Live"),
    ("Live audio unmuted", "Đã bật tiếng âm thanh Live"),
    (
        "Fly through the stage (arrow keys work too)",
        "Bay quanh sân khấu (phím mũi tên cũng dùng được)",
    ),
    ("Rise", "Lên"),
    ("Descend", "Xuống"),
    ("Fly faster", "Bay nhanh hơn"),
    ("Look around", "Nhìn quanh"),
    ("Change the fly speed", "Đổi tốc độ bay"),
    // Live 3D video recording: parameter labels, preset tooltips and probe status.
    ("Match Window", "Khớp cửa sổ"),
    (
        "Record at the Live window size (rounded down to even pixels).",
        "Quay theo kích thước cửa sổ Live (làm tròn xuống số chẵn).",
    ),
    ("Record at 1280×720 (720p).", "Quay ở 1280×720 (720p)."),
    ("Record at 1920×1080 (1080p).", "Quay ở 1920×1080 (1080p)."),
    ("Record at 2560×1440 (1440p).", "Quay ở 2560×1440 (1440p)."),
    ("Record at 3840×2160 (4K).", "Quay ở 3840×2160 (4K)."),
    (
        "Record at 30 fps (smaller files, cinematic motion).",
        "Quay 30 fps (file nhỏ hơn, chuyển động điện ảnh).",
    ),
    (
        "Record at 60 fps (smoother motion, larger files).",
        "Quay 60 fps (chuyển động mượt hơn, file lớn hơn).",
    ),
    ("Standard", "Tiêu chuẩn"),
    ("Cmp", "Gọn"),
    ("Std", "Chuẩn"),
    ("High", "Cao"),
    ("Ultra", "Siêu nét"),
    (
        "Compact — smallest files, about 4 Mbps.",
        "Gọn nhẹ — file nhỏ nhất, khoảng 4 Mbps.",
    ),
    (
        "Standard — balanced quality, about 8 Mbps.",
        "Tiêu chuẩn — chất lượng cân bằng, khoảng 8 Mbps.",
    ),
    (
        "High — sharp footage, about 16 Mbps.",
        "Cao — hình sắc nét, khoảng 16 Mbps.",
    ),
    (
        "Ultra — near-lossless footage, about 28 Mbps.",
        "Siêu nét — gần như không mất dữ liệu, khoảng 28 Mbps.",
    ),
    (
        "MP4 — plays everywhere, ready to seek while uploading.",
        "MP4 — phát được mọi nơi, tua được ngay khi đang tải lên.",
    ),
    (
        "MKV — Matroska, keeps the audio track even after a crash.",
        "MKV — Matroska, giữ được track âm thanh kể cả khi bị treo.",
    ),
    ("Auto (GPU/CPU)", "Tự động (GPU/CPU)"),
    (
        "Use the GPU encoder when it works, otherwise the CPU.",
        "Dùng GPU khi mã hoá được, nếu không thì dùng CPU.",
    ),
    (
        "Always encode on the CPU (most compatible).",
        "Luôn mã hoá bằng CPU (tương thích nhất).",
    ),
    (
        "Encode H.265/HEVC (smaller files, slower on older hardware).",
        "Mã hoá H.265/HEVC (file nhỏ hơn, chậm hơn trên máy cũ).",
    ),
    ("⚠ No usable encoder", "⚠ Không có bộ mã hoá dùng được"),
    ("⚠ Not found", "⚠ Không tìm thấy"),
    (
        "🎬 Recording saved: {} ({} · {}s)",
        "🎬 Đã lưu bản ghi: {} ({} · {}s)",
    ),
    (
        "🎬 Recording failed ({0}): {1}",
        "🎬 Ghi hình thất bại ({0}): {1}",
    ),
    // Live 3D video recording controls (Phase 3): transport, status, parameter card.
    ("Match", "Khớp"),
    ("⏳ Saving…", "⏳ Đang lưu…"),
    ("⏳ Saving", "⏳ Đang lưu"),
    ("Saving the recorded video…", "Đang lưu video vừa quay…"),
    ("⏺ Rec", "⏺ Quay"),
    (
        "Stop recording and save the MP4/MKV file with its audio track",
        "Dừng ghi hình và lưu file MP4/MKV kèm track âm thanh",
    ),
    (
        "Record the Live 3D stage, with its audio, to the video folder (F9)",
        "Ghi hình sân khấu Live 3D kèm âm thanh vào thư mục video (F9)",
    ),
    (
        "Record the Live 3D stage with its audio (F9)",
        "Ghi hình sân khấu Live 3D kèm âm thanh (F9)",
    ),
    (
        "FFmpeg was not found. Set its path in Settings → Game Audio.",
        "Không tìm thấy FFmpeg. Hãy đặt đường dẫn trong Cài đặt → Game Audio.",
    ),
    ("⚪ Idle", "⚪ Chờ"),
    ("{} frames", "{} khung hình"),
    ("{} dropped", "{} khung bị bỏ"),
    (
        "Frames the encoder had to skip because it fell behind the capture clock",
        "Số khung bộ mã hoá phải bỏ vì chạy chậm hơn đồng hồ ghi hình",
    ),
    ("⏹ Stop", "⏹ Dừng"),
    (
        "Stop recording and save the file",
        "Dừng ghi hình và lưu file",
    ),
    (
        "Stop recording and save the video file",
        "Dừng ghi hình và lưu file video",
    ),
    ("📁 Videos", "📁 Video"),
    (
        "Open the video folder in Windows Explorer",
        "Mở thư mục video trong Windows Explorer",
    ),
    (
        "Open the recorded-videos folder in Windows Explorer",
        "Mở thư mục video đã quay trong Windows Explorer",
    ),
    ("Looking for FFmpeg…", "Đang tìm FFmpeg…"),
    (
        "Recording needs FFmpeg. Set its path in Settings → Game Audio, or install it with: winget install Gyan.FFmpeg",
        "Ghi hình cần FFmpeg. Đặt đường dẫn trong Cài đặt → Game Audio, hoặc cài bằng: winget install Gyan.FFmpeg",
    ),
    (
        "Record the Live 3D audio track (AAC)",
        "Ghi cả track âm thanh Live 3D (AAC)",
    ),
    (
        "Mixes the song and its live vocals into the video; turn it off for a silent file",
        "Trộn nhạc và giọng hát live vào video; tắt để có file im lặng",
    ),
    ("Quality:", "Chất lượng:"),
    ("Format:", "Định dạng:"),
    ("Encoder:", "Bộ mã hoá:"),
    ("30 fps", "30 fps"),
    ("60 fps", "60 fps"),
    ("Record at 30 fps", "Quay ở 30 fps"),
    ("Record at 60 fps", "Quay ở 60 fps"),
    ("Saving to {}", "Lưu vào {}"),
    (
        "Videos are saved to the video folder set in Settings.",
        "Video được lưu vào thư mục video đặt trong Cài đặt.",
    ),
    (
        "Load a song before recording.",
        "Hãy tải một bài hát trước khi ghi hình.",
    ),
    (
        "The 3D window is not ready to record.",
        "Cửa sổ 3D chưa sẵn sàng để ghi hình.",
    ),
    (
        "Start / stop Live 3D video recording",
        "Bắt đầu / dừng ghi hình Live 3D",
    ),
    // Settings → Game Audio: video recording directory and FFmpeg rows.
    ("Video Recording Directory", "Thư mục quay video"),
    (
        "Folder where recorded Live 3D videos are saved (MP4 / MKV).",
        "Thư mục lưu video Live 3D đã quay (MP4 / MKV).",
    ),
    ("📂 Browse...", "📂 Duyệt..."),
    (
        "Select a custom video folder",
        "Chọn thư mục video tùy chỉnh",
    ),
    (
        "Select a custom screenshot folder",
        "Chọn thư mục ảnh chụp tùy chỉnh",
    ),
    (
        "Reset video directory to default (exports/videos)",
        "Đặt lại thư mục video về mặc định (exports/videos)",
    ),
    (
        "Open video directory in Windows Explorer",
        "Mở thư mục video trong Windows Explorer",
    ),
    ("FFmpeg Executable", "Tệp thực thi FFmpeg"),
    (
        "FFmpeg is used to encode recorded Live 3D videos. Leave empty to auto-detect it.",
        "FFmpeg dùng để mã hoá video Live 3D đã quay. Để trống để tự động dò.",
    ),
    ("Auto-detect", "Tự động dò"),
    ("Select the FFmpeg executable", "Chọn tệp thực thi FFmpeg"),
    ("🔄 Auto-detect", "🔄 Tự động dò"),
    (
        "Clear the custom path and look for FFmpeg again",
        "Xóa đường dẫn tùy chỉnh và tìm lại FFmpeg",
    ),
    (
        "Install FFmpeg with this command, then press Auto-detect.",
        "Cài FFmpeg bằng lệnh này, rồi bấm Tự động dò.",
    ),
    // Live 3D custom subtitles: source switch, color presets and export toasts.
    ("Custom", "Tùy chỉnh"),
    (
        "Show the subtitle track that ships with the song.",
        "Hiển thị phụ đề đi kèm bài hát.",
    ),
    (
        "Show a custom subtitle file from the subtitles folder.",
        "Hiển thị tệp phụ đề tùy chỉnh trong thư mục phụ đề.",
    ),
    ("Warm Gold", "Vàng ấm"),
    ("Sky Cyan", "Xanh da trời"),
    ("Sakura Pink", "Hồng anh đào"),
    ("Mint Green", "Xanh bạc hà"),
    ("📝 Subtitles exported: {}", "📝 Đã xuất phụ đề: {}"),
    (
        "📝 Subtitles exported: {} (existing translation kept)",
        "📝 Đã xuất phụ đề: {} (giữ nguyên bản dịch đã có)",
    ),
    (
        "⚠️ Subtitle export failed: {}",
        "⚠️ Xuất phụ đề thất bại: {}",
    ),
    // Live 3D custom subtitles: the shared source switch, track picker, export row and font editor.
    ("Game", "Gốc"),
    (
        "Export this song's lyrics as an .srt subtitle file",
        "Xuất lời bài này thành tệp phụ đề .srt",
    ),
    (
        "Open the exported subtitles folder",
        "Mở thư mục phụ đề đã xuất",
    ),
    (
        "Export and translate a subtitle file first.",
        "Hãy xuất và dịch một tệp phụ đề trước.",
    ),
    (
        "Rescan the subtitles folder for this song",
        "Quét lại thư mục phụ đề cho bài này",
    ),
    ("No custom sub", "Chưa có phụ đề tùy chỉnh"),
    (
        "Export this song's lyrics, translate the file, then press ↻",
        "Xuất lời bài này, dịch tệp, rồi bấm ↻",
    ),
    (
        "Export this song's lyrics as an editable .srt in the subtitles folder",
        "Xuất lời bài này thành .srt có thể sửa trong thư mục phụ đề",
    ),
    (
        "Open the subtitles folder in Windows Explorer",
        "Mở thư mục phụ đề trong Windows Explorer",
    ),
    (
        "Font used by the custom subtitles",
        "Phông chữ dùng cho phụ đề tùy chỉnh",
    ),
    (
        "Switch to Custom subtitles to change their font",
        "Chuyển sang phụ đề tùy chỉnh để đổi phông chữ",
    ),
    ("Smaller subtitles", "Thu nhỏ phụ đề"),
    ("Larger subtitles", "Phóng to phụ đề"),
    (
        "Custom subtitle size (10 – 36)",
        "Cỡ phụ đề tùy chỉnh (10 – 36)",
    ),
    (
        "Reset the custom subtitle font",
        "Đặt lại phông chữ phụ đề tùy chỉnh",
    ),
    ("Size:", "Cỡ:"),
    ("Color:", "Màu:"),
    ("↺ Reset style", "↺ Đặt lại kiểu"),
    (
        "Reset the custom subtitle font and colour",
        "Đặt lại phông chữ và màu phụ đề tùy chỉnh",
    ),
    ("Custom subtitle text color", "Màu chữ phụ đề tùy chỉnh"),
    ("Bundled (free licenses)", "Đi kèm (giấy phép miễn phí)"),
    ("Installed on this PC", "Cài trên máy này"),
    ("Game subtitles", "Phụ đề gốc"),
    ("Custom · {}", "Tùy chỉnh · {}"),
    (
        "This file is the exported game lyrics. Translate it, save it, then press ↻.",
        "Tệp này là lời gốc đã xuất. Hãy dịch, lưu, rồi bấm ↻.",
    ),
    ("Subtitle files: {}", "Tệp phụ đề: {}"),
    (
        "Custom subtitle files are never written into the game folder.",
        "Tệp phụ đề tùy chỉnh không bao giờ được ghi vào thư mục game.",
    ),
    ("Sub", "Phụ đề"),
    ("Show the game subtitles again", "Hiện lại phụ đề gốc"),
    (
        "Show the custom subtitle file on the 3D stage",
        "Hiện tệp phụ đề tùy chỉnh trên sân khấu 3D",
    ),
    (
        "An export is already running.",
        "Đang có một lần xuất chạy rồi.",
    ),
    (
        "Set the game folder in Settings → Game Audio first.",
        "Hãy đặt thư mục game trong Cài đặt → Game Audio trước.",
    ),
    (
        "That subtitle file has no cues.",
        "Tệp phụ đề đó không có dòng nào.",
    ),
    ("📝 SUBTITLES", "📝 PHỤ ĐỀ"),
    ("📝 SUBTITLES & FONT", "📝 PHỤ ĐỀ & PHÔNG CHỮ"),
    ("📝 Export Sub", "📝 Xuất phụ đề"),
    ("📝 Export Sub (.srt)", "📝 Xuất phụ đề (.srt)"),
    // Settings → Game Audio: the subtitles directory row.
    ("Subtitles Directory", "Thư mục phụ đề"),
    (
        "Folder for exported and translated subtitle files (SRT / LRC / CSV).",
        "Thư mục chứa tệp phụ đề đã xuất và đã dịch (SRT / LRC / CSV).",
    ),
    (
        "Select a custom subtitles folder",
        "Chọn thư mục phụ đề tùy chỉnh",
    ),
    (
        "Reset subtitles directory to default (exports/subtitles)",
        "Đặt lại thư mục phụ đề về mặc định (exports/subtitles)",
    ),
    (
        "Open subtitles directory in Windows Explorer",
        "Mở thư mục phụ đề trong Windows Explorer",
    ),
    // Settings → Appearance: the Window & Monitor Layout section (Plan1 Phase 4).
    ("Window & Monitor Layout", "Cửa sổ & bố cục màn hình"),
    ("Detected displays", "Màn hình phát hiện được"),
    ("↻ Refresh", "↻ Làm mới"),
    (
        "Re-detect the connected displays now",
        "Dò lại các màn hình đang kết nối",
    ),
    ("Monitor {} · {}", "Màn hình {} · {}"),
    ("Primary", "Chính"),
    ("3D Stage", "Sân khấu 3D"),
    ("Race 3D", "Đua 3D"),
    ("Auto-arrange", "Tự sắp xếp"),
    (
        "Automatically arrange UmaYu, 3D windows and control pop-ups",
        "Tự động sắp xếp UmaYu, cửa sổ 3D và các bảng điều khiển",
    ),
    (
        "Automatically arrange UmaYu, the 3D windows and the control windows when a 3D session opens, closes or changes mode. A window you drag yourself is always left where you put it.",
        "Tự động sắp xếp UmaYu, các cửa sổ 3D và các cửa sổ điều khiển khi một phiên 3D mở, đóng hoặc đổi chế độ. Cửa sổ bạn tự kéo sẽ luôn được giữ nguyên chỗ.",
    ),
    ("Layout", "Bố cục"),
    (
        "How the displays are used when a 3D session opens.",
        "Cách dùng các màn hình khi một phiên 3D mở.",
    ),
    ("Auto (Smart)", "Tự động (thông minh)"),
    (
        "Adapts to the number of displays, the resolution, the DPI and the aspect ratio",
        "Tự thích ứng theo số màn hình, độ phân giải, DPI và tỉ lệ khung hình",
    ),
    ("Cinema Focus", "Tập trung điện ảnh"),
    (
        "Gives the 3D stage as much room as possible, with the controls beside or below it",
        "Dành nhiều chỗ nhất cho sân khấu 3D, các bảng điều khiển nằm bên cạnh hoặc bên dưới",
    ),
    ("Side by Side", "Cạnh nhau"),
    (
        "Keeps UmaYu and the 3D stage visible at the same time",
        "Giữ UmaYu và sân khấu 3D cùng hiển thị một lúc",
    ),
    ("Multi-Monitor", "Nhiều màn hình"),
    (
        "Puts the 3D stage on a secondary landscape display and UmaYu on another",
        "Đặt sân khấu 3D trên một màn hình ngang phụ và UmaYu trên màn hình khác",
    ),
    (
        "Only one display is connected, so this arranges like Auto until a second display is plugged in.",
        "Chỉ có một màn hình đang kết nối, nên bố cục sẽ như Tự động cho tới khi cắm thêm màn hình thứ hai.",
    ),
    ("3D display", "Màn hình 3D"),
    (
        "Which display hosts the Live 3D and Race 3D windows when more than one is connected.",
        "Màn hình nào chứa cửa sổ Live 3D và Đua 3D khi có nhiều hơn một màn hình.",
    ),
    ("Auto (secondary display)", "Tự động (màn hình phụ)"),
    ("⊞ Arrange windows now", "⊞ Sắp xếp cửa sổ ngay"),
    (
        "Move UmaYu, the 3D windows and the control windows into the planned layout right now",
        "Đưa UmaYu, các cửa sổ 3D và các cửa sổ điều khiển vào bố cục đã tính ngay bây giờ",
    ),
    (
        "Arranged UmaYu, the 3D windows and the control windows.",
        "Đã sắp xếp UmaYu, các cửa sổ 3D và các cửa sổ điều khiển.",
    ),
    (
        "Arrange UmaYu, 3D windows and control pop-ups (Ctrl+Shift+L)",
        "Sắp xếp UmaYu, cửa sổ 3D và các bảng điều khiển (Ctrl+Shift+L)",
    ),
    (
        "Arrange UmaYu, the 3D windows and the control windows",
        "Sắp xếp UmaYu, các cửa sổ 3D và các cửa sổ điều khiển",
    ),
    ("Now playing", "Đang phát"),
    ("(Short)", "(Short)"),
    ("(Game-size)", "(Game-size)"),
    // Music tab: the animated player and its shortcuts.
    ("Nothing playing", "Chưa phát bài nào"),
    ("Game", "Game"),
    ("Shuffle", "Phát ngẫu nhiên"),
    ("Previous", "Bài trước"),
    ("Next", "Bài kế tiếp"),
    ("Play / Pause", "Phát / Tạm dừng"),
    ("Loop: Off / All / One", "Lặp: Tắt / Tất cả / Một bài"),
    ("Mute / unmute music", "Tắt / bật tiếng nhạc"),
    (
        "Click to zoom artwork · Hold & drag clockwise/counter-clockwise to scrub vinyl",
        "Nhấn để phóng to ảnh bìa · Giữ & xoay theo/ngược chiều kim đồng hồ để tua đĩa than",
    ),
    ("Vinyl scrubbing", "Tua đĩa than"),
    ("Close player", "Đóng trình phát"),
    ("Open Jukebox", "Mở Hộp nhạc"),
    ("Collapse player", "Thu gọn trình phát"),
    ("Expand player", "Mở rộng trình phát"),
    ("Detach player", "Tách trình phát ra cửa sổ nổi"),
    ("Re-dock player", "Gắn lại trình phát"),
    ("UmaYu Music", "Trình phát nhạc UmaYu"),
    ("Music playback", "Phát nhạc"),
    ("Play / Pause music", "Phát / tạm dừng nhạc"),
    ("Seek -5 s / +5 s", "Tua -5 giây / +5 giây"),
    ("Previous / next track", "Bài trước / bài kế tiếp"),
    ("Toggle shuffle", "Bật / tắt phát ngẫu nhiên"),
    (
        "Cycle loop mode (Off / All / One)",
        "Đổi chế độ lặp (Tắt / Tất cả / Một bài)",
    ),
    (
        "Music keys work only while the Music tab is open, and never while typing in a search box.",
        "Phím nhạc chỉ hoạt động khi đang mở tab Music, và không bao giờ khi đang gõ trong ô tìm kiếm.",
    ),
    (
        "While a Live 3D session is running the Live playback keys keep those keys, so the two never fight.",
        "Khi phiên Live 3D đang chạy, các phím phát Live giữ nguyên những phím đó nên hai bên không tranh nhau.",
    ),
    // Settings → Data and updates: the daily schedule notification and the timezone.
    ("Daily schedule notifications", "Thông báo lịch hằng ngày"),
    (
        "One Windows 11 notification a day at the time you pick, listing what starts, ends and is live today, with the Global server's UTC time beside your own.",
        "Mỗi ngày một thông báo Windows 11 vào giờ bạn chọn, liệt kê những gì bắt đầu, kết thúc và đang diễn ra hôm nay, kèm giờ UTC của server Global bên cạnh giờ của bạn.",
    ),
    (
        "Enable the daily Windows 11 schedule notification",
        "Bật thông báo lịch Windows 11 hằng ngày",
    ),
    ("Send at", "Gửi lúc"),
    (
        "= {}:{} UTC (Global server time)",
        "= {}:{} UTC (giờ server Global)",
    ),
    ("Timezone", "Múi giờ"),
    (
        "The clock every time in UmaYu is shown in — Coming up, cards and the notification. Auto asks a public IP-timezone service and caches the answer for a day; it sends no account or device data.",
        "Múi giờ dùng cho mọi thời điểm trong UmaYu — Sắp diễn ra, các thẻ và thông báo. Tự động hỏi một dịch vụ múi giờ theo IP công khai và lưu kết quả trong một ngày; không gửi dữ liệu tài khoản hay thiết bị.",
    ),
    ("Auto (Internet)", "Tự động (Internet)"),
    (
        "Detect the timezone from the network, so a wrong PC setting cannot shift the clock",
        "Dò múi giờ từ mạng, nên cài đặt sai trên máy không thể làm lệch giờ",
    ),
    ("Manual UTC offset", "Tự đặt độ lệch UTC"),
    (
        "Set the offset yourself, for a VPN or when the lookup is blocked",
        "Tự đặt độ lệch, cho VPN hoặc khi không dò được",
    ),
    ("System (Windows)", "Hệ thống (Windows)"),
    (
        "Use this PC's own Windows timezone, daylight saving included",
        "Dùng múi giờ Windows của máy này, có cả giờ mùa hè",
    ),
    ("Clock: {}", "Đồng hồ: {}"),
    ("↻ Sync now", "↻ Đồng bộ ngay"),
    (
        "Re-sync the clock and re-detect the timezone right now",
        "Đồng bộ lại đồng hồ và dò lại múi giờ ngay",
    ),
    ("Today's notification", "Thông báo hôm nay"),
    (
        "Exactly what the next notification will say: the day's top items, one line each.",
        "Đúng nội dung thông báo sắp tới: những mục chính của ngày hôm nay, mỗi mục một dòng.",
    ),
    ("Nothing to show yet.", "Chưa có gì để hiển thị."),
    ("Sending…", "Đang gửi…"),
    ("🔔 Send test notification", "🔔 Gửi thông báo thử"),
    (
        "Post today's schedule to the Windows notification centre now",
        "Đăng lịch hôm nay vào trung tâm thông báo Windows ngay",
    ),
    // The notification itself.
    ("☀ {} · Today's schedule", "☀ {} · Lịch hôm nay"),
    ("Starts {} · {}", "Bắt đầu {} · {}"),
    ("Ends {} · {}", "Kết thúc {} · {}"),
    ("🏁 {} · {} ({})", "🏁 {} · {} ({})"),
    ("+{} more in Coming up", "+{} mục nữa trong Sắp diễn ra"),
    (
        "Nothing starts or ends today; check Coming up for what is next.",
        "Hôm nay không có gì bắt đầu hay kết thúc; xem Sắp diễn ra để biết mốc tiếp theo.",
    ),
    ("Local {} · Server UTC", "Máy bạn {} · Máy chủ UTC"),
    (
        "Delivered to the Windows notification centre.",
        "Đã gửi tới trung tâm thông báo Windows.",
    ),
    (
        "Delivered as a balloon notification ({})",
        "Đã gửi dạng balloon notification ({})",
    ),
    (
        "Couldn't show the notification: {} (the balloon failed too: {})",
        "Không hiện được thông báo: {} (balloon cũng lỗi: {})",
    ),
    (
        "not synchronised yet; using the PC clock",
        "chưa đồng bộ; đang dùng đồng hồ máy",
    ),
    ("synced {}", "đồng bộ {}"),
    // AI assistant: the Ollama URL guard.
    (
        "The Ollama URL has a space or a hidden character in it.",
        "URL Ollama có dấu cách hoặc ký tự ẩn trong đó.",
    ),
    (
        "The Ollama URL must start with http:// or https://.",
        "URL Ollama phải bắt đầu bằng http:// hoặc https://.",
    ),
    (
        "The Ollama URL has no server address in it.",
        "URL Ollama không có địa chỉ server.",
    ),
    (
        "The Ollama URL must not carry a user name or password; use the server address only.",
        "URL Ollama không được chứa tên đăng nhập hay mật khẩu; chỉ dùng địa chỉ server.",
    ),
    (
        "The Ollama URL must not have a query or a fragment.",
        "URL Ollama không được có query hay fragment.",
    ),
    (
        "A server that isn't on this PC needs \"Allow a non-localhost Ollama server\" turned on in Settings → AI assistant.",
        "Server không nằm trên máy này cần bật \"Allow a non-localhost Ollama server\" trong Cài đặt → AI assistant.",
    ),
    (
        "Allow a non-localhost Ollama server (LAN or remote)",
        "Cho phép Ollama server không phải localhost (LAN hoặc từ xa)",
    ),
    (
        "Allow a non-localhost Ollama server",
        "Cho phép Ollama server không phải localhost",
    ),
    (
        "Off by default: the model runs on this PC and nothing is sent online.",
        "Mặc định tắt: model chạy trên máy này và không gửi gì lên mạng.",
    ),
    (
        "Only localhost, 127.0.0.1 and [::1] are accepted while this is off.",
        "Khi tắt, chỉ chấp nhận localhost, 127.0.0.1 và [::1].",
    ),
    (
        "⚠ A remote server receives your questions and your roster: allow it only on a machine you trust.",
        "⚠ Server từ xa sẽ nhận câu hỏi và roster của bạn: chỉ cho phép trên máy bạn tin cậy.",
    ),
    (
        "Off by default: only localhost, 127.0.0.1 and [::1] are accepted, so the model really does run on this PC.",
        "Mặc định tắt: chỉ chấp nhận localhost, 127.0.0.1 và [::1], để model thật sự chạy trên máy này.",
    ),
    (
        "🌐 Remote Ollama (HTTPS): {} — your prompts leave this PC.",
        "🌐 Ollama từ xa (HTTPS): {} — prompt của bạn rời khỏi máy này.",
    ),
    (
        "🌐 Remote Ollama at {} is blocked until you allow it in Settings → AI assistant.",
        "🌐 Ollama từ xa tại {} đang bị chặn cho tới khi bạn cho phép trong Cài đặt → AI assistant.",
    ),
    (
        "🌐 LAN / remote Ollama over HTTP: {} — unencrypted, and your prompts leave this PC.",
        "🌐 Ollama trong LAN / từ xa qua HTTP: {} — không mã hoá, và prompt của bạn rời khỏi máy này.",
    ),
    // AI assistant: the data-policy warning and the security posture line.
    (
        "⚠ This model's provider may log or train on what you send: don't paste personal data.",
        "⚠ Nhà cung cấp model này có thể ghi log hoặc huấn luyện trên nội dung bạn gửi: đừng dán dữ liệu cá nhân.",
    ),
    ("secret redaction ON", "che secret BẬT"),
    ("secret redaction OFF", "che secret TẮT"),
    ("DPAPI Credential Vault", "Credential Vault (DPAPI)"),
    ("key in RAM only", "key chỉ trong RAM"),
    (
        "Loopback-only local isolation",
        "cô lập cục bộ, chỉ loopback",
    ),
    ("Remote Ollama server · {}", "Ollama server từ xa · {}"),
    (
        "Read-only sandbox · env keys scrubbed · signed MCP bridge · {}",
        "Sandbox chỉ đọc · xoá key khỏi env · MCP bridge có chữ ký · {}",
    ),
    (
        "{} · {} · zero temp files · {}",
        "{} · {} · không tạo file tạm · {}",
    ),
    (
        "Privacy & security: what this backend does with your data",
        "Quyền riêng tư & bảo mật: backend này làm gì với dữ liệu của bạn",
    ),
    // AI assistant: the Privacy & Security card.
    ("🛡 Privacy & Security", "🛡 Quyền riêng tư & bảo mật"),
    (
        "Redact secrets & tokens before sending to cloud AI",
        "Che secret & token trước khi gửi tới AI cloud",
    ),
    (
        "API keys, GitHub tokens, AWS key ids, bearer tokens and private-key blocks are replaced with [REDACTED_SECRET] on the way out. On by default.",
        "API key, GitHub token, AWS key id, bearer token và block private key được thay bằng [REDACTED_SECRET] trên đường ra. Mặc định bật.",
    ),
    (
        "Hide local Windows paths (<USER_HOME>) from cloud AI",
        "Ẩn đường dẫn Windows cục bộ (<USER_HOME>) khỏi AI cloud",
    ),
    (
        "Your profile folder, and so your Windows account name, is replaced with <USER_HOME>\\ before a prompt leaves the app. On by default.",
        "Thư mục profile, và do đó tên tài khoản Windows, được thay bằng <USER_HOME>\\ trước khi prompt rời khỏi app. Mặc định bật.",
    ),
    (
        "Hide trainer name from cloud AI",
        "Ẩn tên trainer khỏi AI cloud",
    ),
    (
        "Your trainer name is replaced with [TRAINER]. Off by default: the name is what makes answers feel personal.",
        "Tên trainer của bạn được thay bằng [TRAINER]. Mặc định tắt: tên chính là thứ làm câu trả lời gần gũi.",
    ),
    (
        "The MCP bridge between the window and its tool server is signed with a per-session 256-bit token, and its folders are readable only by your Windows account.",
        "MCP bridge giữa cửa sổ và tool server được ký bằng token 256-bit sinh theo phiên, và thư mục của nó chỉ tài khoản Windows của bạn đọc được.",
    ),
    // UmaYuLive add-on setup guide (Plan1 Phase 2): prerequisites, toolchain paths, manual steps.
    (
        "📖 Guide: Set up & build UmaYuLive (3D Live & Race 3D)",
        "📖 Hướng dẫn: Cài đặt & build UmaYuLive (Live 3D & Race 3D)",
    ),
    (
        "UmaYuLive is the Unity window that plays Live 3D and Race 3D. It is not bundled with UmaYu: the add-on kit downloads the pinned UmaViewer source on this PC, applies its patches and builds the executable there.",
        "UmaYuLive là cửa sổ Unity phát Live 3D và Race 3D. Nó không đi kèm UmaYu: bộ add-on tải mã nguồn UmaViewer đã khóa phiên bản về máy này, áp các bản vá và build ra tệp chạy tại chỗ.",
    ),
    ("Unity Editor", "Unity Editor"),
    ("IL2CPP module", "Module IL2CPP"),
    ("VS C++ Build Tools", "C++ Build Tools của VS"),
    ("↻ Recheck", "↻ Kiểm tra lại"),
    ("Probe the build tools again", "Dò lại bộ công cụ build"),
    ("Unity Editor path", "Đường dẫn Unity Editor"),
    (
        "Auto-detected from Unity Hub; set it only when detection misses your editor.",
        "Tự dò qua Unity Hub; chỉ đặt khi không tìm thấy bản Unity của bạn.",
    ),
    ("Select Unity.exe", "Chọn tệp Unity.exe"),
    (
        "Clear the override and detect the editor again",
        "Xóa đường dẫn ghi đè và dò lại editor",
    ),
    ("Looking for the build tools…", "Đang tìm bộ công cụ build…"),
    (
        "⚠ No compatible Unity Editor found",
        "⚠ Không tìm thấy Unity Editor tương thích",
    ),
    ("Setup workspace", "Thư mục làm việc"),
    (
        "Where the add-on, the pinned UmaViewer source, the patched project and the build output are stored.",
        "Nơi lưu bộ add-on, mã nguồn UmaViewer đã khóa, dự án đã vá và thư mục build.",
    ),
    ("Select the workspace folder", "Chọn thư mục làm việc"),
    ("{} · {} free", "{} · còn trống {}"),
    ("Not measured", "Chưa đo được"),
    (
        "UmaYuLive.exe looks complete.",
        "UmaYuLive.exe có vẻ đã đầy đủ.",
    ),
    (
        "UmaYuLive.exe is missing {} — build again.",
        "UmaYuLive.exe thiếu {} — hãy build lại.",
    ),
    ("1. Install the build tools", "1. Cài bộ công cụ build"),
    (
        "Install Unity 2022.3.62f3 (or 2022.3.62f1) through Unity Hub with the Windows Build Support (IL2CPP) module, and Visual Studio 2022 with Desktop development with C++.",
        "Cài Unity 2022.3.62f3 (hoặc 2022.3.62f1) qua Unity Hub kèm module Windows Build Support (IL2CPP), và Visual Studio 2022 với Desktop development with C++.",
    ),
    (
        "2. Download the UmaYuLive add-on kit",
        "2. Tải bộ add-on UmaYuLive",
    ),
    (
        "Get the kit from Nyakij/UmaYuLive below, then double-click Setup-UmaYuLive.bat and choose [2] to download UmaViewer, apply all 64 patches and build UmaYuLive.exe.",
        "Tải bộ kit từ kho Nyakij/UmaYuLive bên dưới, rồi bấm đúp Setup-UmaYuLive.bat và chọn [2] để tải UmaViewer, áp toàn bộ 64 bản vá và build UmaYuLive.exe.",
    ),
    (
        "3. Check the build tools (optional)",
        "3. Kiểm tra bộ công cụ build (tùy chọn)",
    ),
    (
        "Menu entry [5] prints which piece is missing without changing anything.",
        "Mục [5] trong menu in ra thành phần còn thiếu mà không thay đổi gì.",
    ),
    (
        "4. Select the built UmaYuLive.exe",
        "4. Chọn tệp UmaYuLive.exe vừa build",
    ),
    (
        "Point the Unity Live executable above at the built file with 📁 Browse…, then press 🔌 Test connection.",
        "Trỏ ô Unity Live executable ở trên vào tệp vừa build bằng 📁 Browse…, rồi bấm 🔌 Test connection.",
    ),
    ("Why commit 07f82e9f", "Vì sao phải dùng commit 07f82e9f"),
    (
        "The 64 patches are written against UmaViewer commit 07f82e9f (2026-07-18). Newer UmaViewer revisions changed the files those patches edit, so the setup stops on a SHA-256 mismatch instead of leaving a half-patched project.",
        "64 bản vá được viết cho UmaViewer commit 07f82e9f (2026-07-18). Các bản UmaViewer mới hơn đã đổi đúng những tệp mà bản vá sửa, nên bộ cài dừng ở lỗi lệch SHA-256 thay vì để lại một dự án vá dở.",
    ),
    ("Antivirus note", "Lưu ý về phần mềm diệt virus"),
    (
        "Some antivirus products flag Assets/Plugins/CySpringPlugin.dll from UmaViewer 07f82e9f. It is upstream's legacy physics DLL, not UmaYu code: if the setup says the file is missing, add an exclusion for the build folder and run it again.",
        "Một số phần mềm diệt virus gắn cờ tệp Assets/Plugins/CySpringPlugin.dll của UmaViewer 07f82e9f. Đó là DLL vật lý cũ của upstream, không phải mã của UmaYu: nếu bộ cài báo thiếu tệp này, hãy thêm loại trừ cho thư mục build rồi chạy lại.",
    ),
    ("Default build location: {}", "Vị trí build mặc định: {}"),
    (
        "⚙ Open Setup & Auto-Build in Settings",
        "⚙ Mở phần thiết lập & auto-build trong Cài đặt",
    ),
    (
        "Build tools check, the setup guide and the automatic build live in Settings → Game audio",
        "Phần kiểm tra bộ công cụ, hướng dẫn cài đặt và build tự động nằm trong Cài đặt → Âm thanh game",
    ),
    // Settings: the automatic UmaYuLive setup card (Plan1 Phase 5): buttons, status panel, log,
    // result and the per-failure reasons the panel and the toast show.
    (
        "🚀 Automatic Setup & Build (UmaYuLive)",
        "🚀 Thiết lập & build tự động (UmaYuLive)",
    ),
    (
        "Downloads the add-on kit and the pinned UmaViewer source, verifies every patch, installs the add-on and builds UmaYuLive.exe in the workspace. If a step fails, the manual route below still works.",
        "Tải bộ add-on và mã nguồn UmaViewer đã khóa, kiểm tra từng bản vá, cài các tệp add-on rồi build UmaYuLive.exe trong thư mục làm việc. Nếu một bước thất bại, cách làm thủ công bên dưới vẫn dùng được.",
    ),
    ("⬇ Auto-download, Patch & Build", "⬇ Tự tải, vá & build"),
    (
        "Download, patch and compile UmaYuLive.exe with Unity in batch mode",
        "Tải, vá và biên dịch UmaYuLive.exe bằng Unity ở chế độ batch",
    ),
    (
        "🔧 Prepare Unity Project Only",
        "🔧 Chỉ chuẩn bị dự án Unity",
    ),
    (
        "Stages 1–4 only: download, patch and install the add-on, leaving the Unity project ready to open or build yourself",
        "Chỉ giai đoạn 1–4: tải, vá và cài add-on, để dự án Unity sẵn sàng cho bạn tự mở hoặc build",
    ),
    ("■ Cancel", "■ Hủy"),
    (
        "Stop the running download or the Unity build",
        "Dừng bản tải hoặc bản build Unity đang chạy",
    ),
    (
        "Choose the toolchain and the workspace in ⚙ Advanced / Offline options, in the automatic setup card above.",
        "Chọn bộ công cụ và thư mục làm việc trong ⚙ Tùy chọn nâng cao / Offline, ở thẻ thiết lập tự động bên trên.",
    ),
    ("Fetching the add-on kit", "Đang lấy bộ add-on"),
    ("Downloading UmaViewer", "Đang tải UmaViewer"),
    ("Applying the patches", "Đang áp các bản vá"),
    ("Installing the add-on files", "Đang cài các tệp add-on"),
    ("Building UmaYuLive.exe", "Đang build UmaYuLive.exe"),
    ("Starting…", "Đang bắt đầu…"),
    ("✔ Finished", "✔ Hoàn tất"),
    ("Step {}/{}: {}", "Bước {}/{}: {}"),
    ("Elapsed {}", "Đã chạy {}"),
    ("add-on kit", "bộ add-on"),
    ("{} · {} of {}", "{} · {} / {}"),
    ("{} · {} downloaded", "{} · đã tải {}"),
    ("Importing assets", "Đang import asset"),
    ("Compiling C# scripts", "Đang biên dịch script C#"),
    ("Building scenes", "Đang build scene"),
    ("Converting IL2CPP", "Đang chuyển sang IL2CPP"),
    ("Compiling C++ / linking", "Đang biên dịch C++ / liên kết"),
    ("Build succeeded", "Build thành công"),
    ("📄 Open build log", "📄 Mở log build"),
    ("📁 Open workspace", "📁 Mở thư mục làm việc"),
    ("📜 Live log", "📜 Log trực tiếp"),
    (
        "✔ Project ready: {} patches applied, {} add-on files installed.",
        "✔ Dự án đã sẵn sàng: đã áp {} bản vá, cài {} tệp add-on.",
    ),
    (
        "UmaYuLive.exe built and selected: {}",
        "Đã build và chọn UmaYuLive.exe: {}",
    ),
    (
        "Unity project ready in {} — build it in Unity, or select an existing UmaYuLive.exe below.",
        "Dự án Unity đã sẵn sàng trong {} — hãy build trong Unity, hoặc chọn một UmaYuLive.exe có sẵn bên dưới.",
    ),
    (
        "Automatic setup failed: {}",
        "Thiết lập tự động thất bại: {}",
    ),
    ("⚠ Setup failed: {}", "⚠ Thiết lập thất bại: {}"),
    (
        "The manual route below is unaffected: build with the kit, or point Unity Live executable at an existing UmaYuLive.exe.",
        "Cách làm thủ công bên dưới không bị ảnh hưởng: build bằng bộ kit, hoặc trỏ Unity Live executable vào một UmaYuLive.exe có sẵn.",
    ),
    (
        "⚙ Advanced / Offline options",
        "⚙ Tùy chọn nâng cao / Offline",
    ),
    (
        "Local UmaYuLive add-on folder",
        "Thư mục add-on UmaYuLive cục bộ",
    ),
    (
        "A local clone of Nyakij/UmaYuLive to read the patches and add-on files from, instead of downloading the kit. Leave it empty to download.",
        "Bản clone cục bộ của Nyakij/UmaYuLive để đọc các bản vá và tệp add-on thay vì tải bộ kit. Để trống nếu muốn tải.",
    ),
    ("Download from GitHub", "Tải từ GitHub"),
    (
        "Select the UmaYuLive add-on folder",
        "Chọn thư mục add-on UmaYuLive",
    ),
    ("🗑 Clear", "🗑 Xóa"),
    (
        "Download the add-on kit from GitHub again",
        "Tải lại bộ add-on từ GitHub",
    ),
    (
        "Clean Unity debug files after build",
        "Dọn tệp debug của Unity sau khi build",
    ),
    (
        "Remove the _DoNotShip folders, _BackUpThisFolder folders and .pdb symbols a successful build leaves behind.",
        "Xóa các thư mục _DoNotShip, _BackUpThisFolder và tệp ký hiệu .pdb mà một lần build thành công để lại.",
    ),
    (
        "Remove PDB and DoNotShip artifacts after a successful build",
        "Xóa tệp PDB và DoNotShip sau khi build thành công",
    ),
    // The automatic setup's failure reasons.
    ("the run was cancelled", "phiên chạy đã bị hủy"),
    (
        "curl.exe was not found — Windows ships it in System32",
        "Không tìm thấy curl.exe — Windows có sẵn trong System32",
    ),
    (
        "refused a download that is not HTTPS: {}",
        "Từ chối tải vì không phải HTTPS: {}",
    ),
    (
        "downloading {} failed — check the connection and try again",
        "Tải {} thất bại — kiểm tra kết nối rồi thử lại",
    ),
    (
        "the downloaded archive could not be read: {}",
        "Không đọc được tệp nén đã tải: {}",
    ),
    (
        "the add-on kit is not usable: {}",
        "Bộ add-on không dùng được: {}",
    ),
    (
        "the kit names another upstream than the pinned UmaViewer: {}",
        "Bộ kit trỏ tới upstream khác UmaViewer đã khóa: {}",
    ),
    (
        "refused an unsafe path: {}",
        "Từ chối đường dẫn không an toàn: {}",
    ),
    (
        "{} disappeared right after extraction: an antivirus quarantined it. Add an exclusion for the workspace folder and run again — the file comes from UmaViewer 07f82e9f, not from UmaYu.",
        "{} biến mất ngay sau khi giải nén: phần mềm diệt virus đã cách ly tệp này. Hãy thêm loại trừ cho thư mục làm việc rồi chạy lại — tệp này thuộc UmaViewer 07f82e9f, không phải của UmaYu.",
    ),
    (
        "no compatible Unity Editor: found {}, need 2022.3.62f3 or 2022.3.62f1",
        "Không có Unity Editor tương thích: thấy {}, cần 2022.3.62f3 hoặc 2022.3.62f1",
    ),
    (
        "no Unity Editor was found — install 2022.3.62f3 or 2022.3.62f1 through Unity Hub with the Windows IL2CPP module",
        "Không tìm thấy Unity Editor — hãy cài 2022.3.62f3 hoặc 2022.3.62f1 qua Unity Hub kèm module IL2CPP cho Windows",
    ),
    (
        "Unity {} has no Windows IL2CPP playback module — add it in Unity Hub",
        "Unity {} không có module IL2CPP cho Windows — hãy thêm trong Unity Hub",
    ),
    (
        "{} is running — stop the Live 3D window and try again",
        "{} đang chạy — hãy đóng cửa sổ Live 3D rồi thử lại",
    ),
    (
        "the Unity build failed (exit code {})",
        "Build Unity thất bại (mã thoát {})",
    ),
    ("the Unity build was terminated", "Build Unity bị dừng"),
    (
        "{} was written without {} — build again",
        "{} được tạo ra nhưng thiếu {} — hãy build lại",
    ),
    (
        "{} matches neither the pinned UmaViewer source nor the patched result — delete the workspace project folder and run again",
        "{} không khớp cả mã nguồn UmaViewer đã khóa lẫn kết quả đã vá — hãy xóa thư mục project trong workspace rồi chạy lại",
    ),
    (
        "patching {} did not reproduce the pinned result",
        "vá {} không tạo ra đúng kết quả đã khóa",
    ),
    (
        "{} is not a valid patch document: {}",
        "{} không phải tài liệu vá hợp lệ: {}",
    ),
    ("{} {} failed: {}", "{} {} thất bại: {}"),
    // Pre-existing Game audio rows that had no Vietnamese entry yet.
    (
        "The UmaYu icon in the Windows system tray: quick playback controls, and closing the window can hide the app instead of quitting.",
        "Biểu tượng UmaYu trong khay hệ thống Windows: điều khiển phát nhanh, và đóng cửa sổ có thể ẩn app thay vì thoát.",
    ),
    (
        "Live DevTools (developer)",
        "Live DevTools (nhà phát triển)",
    ),
    (
        "Developer tool popup for inspecting and overriding the Live 3D stage at runtime; hidden by default.",
        "Cửa sổ công cụ nhà phát triển để xem và ghi đè sân khấu Live 3D khi đang chạy; mặc định ẩn.",
    ),
    // Settings → About: the unofficial UmaYuChi plug-in gate (`plugin_gate.rs`).
    (
        "TEST (unofficial plug-in)",
        "TEST (plug-in không chính thức)",
    ),
    (
        "Access to the unofficial UmaYuChi companion. Turn TEST on, then press the arrow-key pass while this window holds the keyboard.",
        "Quyền truy cập companion UmaYuChi không chính thức. Bật TEST, rồi bấm chuỗi phím mũi tên khi cửa sổ này đang giữ bàn phím.",
    ),
    ("TEST", "TEST"),
    (
        "Off keeps the plug-in locked and forgets the pass; On waits for the arrow-key pass in this window.",
        "Off giữ plug-in bị khoá và quên chuỗi phím; On chờ chuỗi phím mũi tên ngay trong cửa sổ này.",
    ),
    ("UmaYuChi stays locked", "UmaYuChi tiếp tục bị khoá"),
    ("Wait for the arrow-key pass", "Chờ chuỗi phím mũi tên"),
    (
        "TEST is off: UmaYuChi is locked again and the pass is forgotten.",
        "TEST đã tắt: UmaYuChi bị khoá lại và chuỗi phím bị xoá.",
    ),
    ("TEST enabled", "Đã bật TEST"),
    ("Locked", "Đang khoá"),
    ("Arrow-key pass: {} of 8", "Chuỗi phím mũi tên: {} trên 8"),
    ("Open UmaYuChi", "Mở UmaYuChi"),
    ("UmaYuChi is starting.", "UmaYuChi đang khởi động."),
    (
        "UmaYuChi.exe was not found beside UmaYu. Place UmaYuChi.exe and umayuchi_core.dll in UmaYu's folder, or choose UmaYuChi.exe in Settings → About.",
        "Không tìm thấy UmaYuChi.exe cạnh UmaYu. Hãy đặt UmaYuChi.exe và umayuchi_core.dll vào cùng thư mục với UmaYu, hoặc chọn UmaYuChi.exe trong Cài đặt → Giới thiệu.",
    ),
    (
        "The saved UmaYuChi.exe path is not a local .exe path: {}",
        "Đường dẫn UmaYuChi.exe đã lưu không phải đường dẫn .exe cục bộ: {}",
    ),
    (
        "The saved UmaYuChi.exe path goes through a shortcut or junction: {}",
        "Đường dẫn UmaYuChi.exe đã lưu đi qua shortcut hoặc junction: {}",
    ),
    (
        "The saved UmaYuChi.exe file was not found: {}",
        "Không tìm thấy file UmaYuChi.exe đã lưu: {}",
    ),
    ("UmaYuChi.exe location", "Vị trí UmaYuChi.exe"),
    (
        "Where UmaYuChi.exe is looked for. Leave empty to use the copy beside UmaYu.",
        "Nơi tìm UmaYuChi.exe. Để trống để dùng bản sao cạnh UmaYu.",
    ),
    ("Beside UmaYu", "Cạnh UmaYu"),
    ("Not found", "Không tìm thấy"),
    ("Choose…", "Chọn…"),
    ("Select UmaYuChi.exe", "Chọn UmaYuChi.exe"),
    ("Use beside UmaYu", "Dùng bản cạnh UmaYu"),
    (
        "Clear the saved path and use the copy beside UmaYu",
        "Xoá đường dẫn đã lưu và dùng bản sao cạnh UmaYu",
    ),
    ("Saved path is valid.", "Đường dẫn đã lưu hợp lệ."),
    (
        "Using the copy beside UmaYu.",
        "Đang dùng bản sao cạnh UmaYu.",
    ),
    (
        "Using the UMAYUCHI_EXE development override.",
        "Đang dùng biến môi trường phát triển UMAYUCHI_EXE.",
    ),
    (
        "No UmaYuChi.exe found beside UmaYu.",
        "Không thấy UmaYuChi.exe cạnh UmaYu.",
    ),
    (
        "UmaYuChi could not start: {}",
        "Không khởi động được UmaYuChi: {}",
    ),
    (
        "The pass matched, but the unlock token could not be written to settings.json.",
        "Chuỗi phím đã đúng, nhưng không ghi được token mở khoá vào settings.json.",
    ),
    (
        "The TEST switch could not be written to settings.json, so nothing changed.",
        "Không ghi được công tắc TEST vào settings.json nên không có gì thay đổi.",
    ),
    (
        "TEST is off in this window, but the unlock token could not be removed from settings.json.",
        "TEST đã tắt trong cửa sổ này, nhưng không xoá được token mở khoá khỏi settings.json.",
    ),
    (
        "Turn TEST on and enter the arrow-key pass before opening UmaYuChi.",
        "Hãy bật TEST và nhập chuỗi phím mũi tên trước khi mở UmaYuChi.",
    ),
    // Ask: watchdog banners, recovery actions and grounding checks.
    (
        "Race simulations and approval cards pause this timer.",
        "Mô phỏng đua và thẻ phê duyệt sẽ tạm dừng đồng hồ đếm này.",
    ),
    (
        "⌛ Still waiting after {}s — no response yet.",
        "⌛ Vẫn đang chờ sau {} giây — chưa có phản hồi.",
    ),
    (
        "⏱ No response for {}s: the request was cancelled and retried once automatically.",
        "⏱ Không có phản hồi trong {} giây: yêu cầu đã bị huỷ và tự động thử lại một lần.",
    ),
    (
        "⏱ No response for {}s: the request was cancelled. Partial output is kept.",
        "⏱ Không có phản hồi trong {} giây: yêu cầu đã bị huỷ. Phần output dở dang được giữ lại.",
    ),
    ("sentences", "các câu"),
    ("lines", "các dòng"),
    ("a repeating pattern", "một chu kỳ lặp lại"),
    (
        "🔁 The answer started repeating {}; it was stopped and trimmed.",
        "🔁 Câu trả lời đã bắt đầu lặp lại {} nên đã bị dừng và cắt bỏ phần lặp.",
    ),
    (
        "🔁 Blocked an identical repeated '{}' tool call ({} times). The assistant was told to use the result it already has.",
        "🔁 Đã chặn lệnh gọi tool '{}' lặp lại y hệt ({} lần). Trợ lý đã được nhắc dùng kết quả nó đã có.",
    ),
    (
        "🔁 Blocked a repeatedly failing '{}' tool call ({} failures in a row). The assistant was told to use the error and try another approach.",
        "🔁 Đã chặn lệnh gọi tool '{}' lặp lại lỗi ({} lần liên tiếp). Trợ lý đã được nhắc đọc lỗi và thử cách khác.",
    ),
    (
        "🛑 Stopped after repeated identical '{}' tool calls ({} times).",
        "🛑 Đã dừng sau khi lệnh gọi tool '{}' lặp lại y hệt ({} lần).",
    ),
    (
        "🛑 Stopped after repeated failing '{}' tool calls ({} failures in a row).",
        "🛑 Đã dừng sau khi lệnh gọi tool '{}' lặp lại lỗi ({} lần liên tiếp).",
    ),
    (
        "• It claims a simulation result, but no simulation tool ran in this question.",
        "• Câu trả lời nhận là có kết quả mô phỏng, nhưng không có tool mô phỏng nào chạy trong câu hỏi này.",
    ),
    (
        "• It cites IDs that are not in the game data: {}",
        "• Câu trả lời nhắc tới các ID không có trong dữ liệu game: {}",
    ),
    (
        "• It was cut off by the length limit.",
        "• Câu trả lời bị cắt vì chạm giới hạn độ dài.",
    ),
    (
        "• It ended without an answer after using tools.",
        "• Câu trả lời kết thúc mà không có nội dung sau khi dùng tool.",
    ),
    (
        "🔎 Check this answer with tools:",
        "🔎 Hãy kiểm tra câu trả lời này bằng tool:",
    ),
    ("⚠ Request failed:", "⚠ Yêu cầu thất bại:"),
    ("Error", "Lỗi"),
    ("↻ Retry", "↻ Thử lại"),
    ("▶ Continue cleanly", "▶ Tiếp tục sạch"),
    ("🔍 Verify with tools", "🔍 Kiểm chứng bằng tool"),
    (
        "Continue from where you stopped. Do not repeat anything you already wrote.",
        "Tiếp tục từ chỗ bạn đã dừng. Đừng lặp lại bất cứ điều gì bạn đã viết.",
    ),
    (
        "Verify your previous answer with the tools: check every numeric ID against the game data, and run the relevant simulation before keeping any simulation claim. Correct anything that is not grounded.",
        "Hãy kiểm chứng câu trả lời trước bằng tool: đối chiếu mọi ID số với dữ liệu game, và chạy mô phỏng liên quan trước khi giữ lại khẳng định mô phỏng nào. Sửa mọi nội dung không có căn cứ.",
    ),
    (
        "Blocked an identical repeated '{}' tool call ({} times).",
        "Đã chặn lệnh gọi tool '{}' lặp lại y hệt ({} lần).",
    ),
    (
        "Stopped after repeated identical '{}' tool calls ({} times).",
        "Đã dừng sau khi lệnh gọi tool '{}' lặp lại y hệt ({} lần).",
    ),
    (
        "Blocked a repeatedly failing '{}' tool call ({} failures in a row).",
        "Đã chặn lệnh gọi tool '{}' lặp lại lỗi ({} lần liên tiếp).",
    ),
    (
        "Stopped after repeated '{}' tool failures ({} in a row).",
        "Đã dừng sau khi tool '{}' lỗi lặp lại ({} lần liên tiếp).",
    ),
    (
        "Stopped by the watchdog because the turn was repeating tool calls.",
        "Đã dừng bởi watchdog vì lượt trả lời đang lặp lại lệnh gọi tool.",
    ),
    ("Attach files", "Đính kèm tệp"),
    ("Supported files", "Tệp được hỗ trợ"),
    (
        "You can attach at most {} files.",
        "Bạn chỉ có thể đính kèm tối đa {} tệp.",
    ),
    (
        "{} is a link or reparse point; attach the real file instead.",
        "{} là liên kết hoặc điểm reparse; hãy đính kèm tệp thật thay thế.",
    ),
    ("{} could not be read: {}", "Không thể đọc {}: {}"),
    ("{} is not a file.", "{} không phải là tệp."),
    (
        "{}: this file type is not supported.",
        "{}: loại tệp này không được hỗ trợ.",
    ),
    (
        "{}: this model does not accept {} files.",
        "{}: model này không nhận tệp {}.",
    ),
    ("{} is empty.", "{} trống."),
    (
        "{} is too large ({}); the {} limit is {}.",
        "{} quá lớn ({}); giới hạn cho {} là {}.",
    ),
    (
        "Attachments would exceed the {} total limit.",
        "Tệp đính kèm sẽ vượt quá giới hạn tổng {}.",
    ),
    (
        "{} could not be read as an image.",
        "Không thể đọc {} như ảnh.",
    ),
    (
        "{} is not a valid PDF file.",
        "{} không phải tệp PDF hợp lệ.",
    ),
    (
        "{} is not valid UTF-8 text.",
        "{} không phải văn bản UTF-8 hợp lệ.",
    ),
    (
        "{} can't be sent to this model.",
        "Không thể gửi {} tới model này.",
    ),
    (
        "Images, video and documents (PDF, text)",
        "Hình ảnh, video và tài liệu (PDF, văn bản)",
    ),
    (
        "Images and documents (PDF, text)",
        "Hình ảnh và tài liệu (PDF, văn bản)",
    ),
    ("Images and text documents", "Hình ảnh và tài liệu văn bản"),
    ("Text only", "Chỉ văn bản"),
    ("Image", "Hình ảnh"),
    ("Video", "Video"),
    ("Document", "Tài liệu"),
    (
        "Removed {} attachment(s) the selected model cannot accept.",
        "Đã gỡ {} tệp đính kèm mà model đang chọn không nhận.",
    ),
    ("Remove attachment", "Gỡ tệp đính kèm"),
    (
        "Attach images, videos or documents",
        "Đính kèm hình ảnh, video hoặc tài liệu",
    ),
    ("{}: {} — accepts {}", "{}: {} — nhận {}"),
    ("{}: {} — text only", "{}: {} — chỉ văn bản"),
    (
        "Start a new chat (on the Ask tab)",
        "Bắt đầu cuộc trò chuyện mới (trên tab Ask)",
    ),
    ("✨ + New chat", "✨ + Cuộc trò chuyện mới"),
    (
        "Start a new chat (Ctrl+N)",
        "Bắt đầu cuộc trò chuyện mới (Ctrl+N)",
    ),
    ("New chat", "Cuộc trò chuyện mới"),
    ("Message history", "Lịch sử tin nhắn"),
    (
        "No saved chats yet. Answers are saved here automatically.",
        "Chưa có trò chuyện nào được lưu. Câu trả lời sẽ tự động được lưu tại đây.",
    ),
    ("Filter chats", "Lọc trò chuyện"),
    (
        "No chats match the filter.",
        "Không có trò chuyện nào khớp bộ lọc.",
    ),
    ("just now", "vừa xong"),
    ("{}m ago", "{} phút trước"),
    ("{}h ago", "{} giờ trước"),
    ("{}d ago", "{} ngày trước"),
    ("Delete this chat", "Xóa trò chuyện này"),
    (
        "Could not save chat history: {}",
        "Không thể lưu lịch sử trò chuyện: {}",
    ),
    ("Could not load that chat.", "Không thể tải trò chuyện đó."),
    (
        "Loaded from chat history. This local backend starts a fresh session.",
        "Đã tải từ lịch sử trò chuyện. Backend cục bộ này bắt đầu một phiên mới.",
    ),
    ("💬 Chat history", "💬 Lịch sử trò chuyện"),
    (
        "Saved chats are kept on this PC in %APPDATA%\\UmaYu\\chat_history with owner-only permissions; no API keys or raw media are stored.",
        "Trò chuyện đã lưu được giữ trên máy này trong %APPDATA%\\UmaYu\\chat_history với quyền chỉ chủ máy; không lưu API key hay media gốc.",
    ),
    ("Maximum saved chats", "Số trò chuyện đã lưu tối đa"),
    (
        "Oldest chats are removed automatically when the limit is reached.",
        "Trò chuyện cũ nhất sẽ tự động bị xóa khi đạt giới hạn.",
    ),
    (
        "🗑 Clear all chat history",
        "🗑 Xóa toàn bộ lịch sử trò chuyện",
    ),
    (
        "Delete every saved chat? This cannot be undone.",
        "Xóa mọi trò chuyện đã lưu? Không thể hoàn tác.",
    ),
    ("⚠ Clear all", "⚠ Xóa tất cả"),
    // Phase 8 - Beta AI Chat UI
    ("🧪 Beta AI Chat Interface", "🧪 Giao diện Beta AI Chat"),
    ("🧪 Beta AI Chat UI", "🧪 Giao diện Beta AI Chat"),
    (
        "A modern Prompt Bond-inspired chat layout with an ambient backdrop, collapsible history rail, structured tool work rows and a floating glass composer. It is the default Ask layout; uncheck below to use the Classic layout. Switching is instant and keeps your conversation.",
        "Bố cục trò chuyện lấy cảm hứng Prompt Bond hiện đại với nền ambient, thanh lịch sử thu gọn, dòng công việc công cụ có cấu trúc và hộp soạn thảo kính nổi. Đây là bố cục mặc định của tab Hỏi đáp; bỏ chọn bên dưới để dùng bố cục Classic. Chuyển ngay lập tức và giữ nguyên cuộc trò chuyện.",
    ),
    (
        "Beta AI Chat UI is the default. Switch back to Classic UI in Settings → AI assistant.",
        "Beta AI Chat UI là mặc định. Chuyển lại Classic UI trong Cài đặt → Trợ lý AI.",
    ),
    (
        "The Beta AI Chat interface is now the default Ask layout, with an ambient backdrop, collapsible history sidebar, structured tool rows and a floating composer. It is still in Beta and may change.",
        "Giao diện Beta AI Chat giờ là bố cục mặc định của tab Hỏi đáp, với nền ambient, thanh bên lịch sử thu gọn, dòng công cụ có cấu trúc và hộp soạn thảo nổi. Giao diện vẫn đang ở Beta và có thể thay đổi.",
    ),
    (
        "To return to the Classic UI anytime:",
        "Để quay lại Classic UI bất cứ lúc nào:",
    ),
    (
        "Settings → AI assistant → Beta AI Chat Interface, then uncheck “Use the Beta AI Chat UI on the Ask tab”. Switching is instant and keeps your conversation.",
        "Cài đặt → Trợ lý AI → Giao diện Beta AI Chat, sau đó bỏ chọn “Dùng giao diện Beta AI Chat trên tab Hỏi đáp”. Chuyển ngay lập tức và giữ nguyên cuộc trò chuyện.",
    ),
    ("Got it, keep Beta UI", "Đã hiểu, giữ Beta UI"),
    ("Switch to Classic UI", "Chuyển sang Classic UI"),
    ("⚙ Open AI settings", "⚙ Mở cài đặt AI"),
    (
        "Switched to the Classic Ask UI. Re-enable Beta UI in Settings → AI assistant.",
        "Đã chuyển sang Classic Ask UI. Bật lại Beta UI trong Cài đặt → Trợ lý AI.",
    ),
    (
        "Use the Beta AI Chat UI on the Ask tab",
        "Dùng giao diện Beta AI Chat trên tab Hỏi đáp",
    ),
    (
        "Animate the ambient backdrop (pause to save CPU/GPU)",
        "Chuyển động nền ambient (tạm dừng để tiết kiệm CPU/GPU)",
    ),
    (
        "Change model or backend in Settings → AI assistant",
        "Đổi model hoặc backend trong Cài đặt → Trợ lý AI",
    ),
    ("Pause motion", "Tạm dừng chuyển động"),
    ("Play motion", "Tiếp tục chuyển động"),
    (
        "Pause or resume the gentle ambient backdrop motion",
        "Tạm dừng hoặc tiếp tục chuyển động nền ambient nhẹ nhàng",
    ),
    (
        "Toggle chat history sidebar",
        "Bật/tắt thanh bên lịch sử trò chuyện",
    ),
    ("{} in · {} out", "{} vào · {} ra"),
    (
        "What would you like to plan today?",
        "Hôm nay bạn muốn lên kế hoạch gì?",
    ),
    (
        "Earlier exchanges ({}) · Show less",
        "Trao đổi trước đó ({}) · Thu gọn",
    ),
    (
        "Earlier exchanges ({}) · Show all",
        "Trao đổi trước đó ({}) · Hiện tất cả",
    ),
    ("Copy answer", "Sao chép câu trả lời"),
    ("Result", "Kết quả"),
    ("Approval", "Phê duyệt"),
    ("Watchdog", "Giám sát"),
    // Card gallery.
    ("Card gallery", "Ảnh thẻ"),
    (
        "Browse all the latest support card artwork in the game with instant name search.",
        "Xem toàn bộ ảnh support card mới nhất trong game, tìm theo tên tức thì.",
    ),
    (
        "Browse every support card in the game, newest first, with instant search.",
        "Duyệt toàn bộ ảnh support card trong game, mới nhất trước, kèm tìm kiếm tức thì.",
    ),
    (
        "🔍 Search card, uma, ID or skill hint (Ctrl+F)",
        "🔍 Tìm thẻ, uma, ID hoặc gợi ý skill (Ctrl+F)",
    ),
    ("✖ Clear", "✖ Xóa"),
    ("✖ Close", "✖ Đóng"),
    ("Source", "Nguồn"),
    ("Global DB", "Global DB"),
    ("Local Global", "Local Global"),
    ("Local JP", "Local JP"),
    ("Oldest first", "Cũ nhất trước"),
    ("Name (A–Z)", "Tên (A–Z)"),
    ("Rarity (high to low)", "Độ hiếm (cao đến thấp)"),
    ("ID (high to low)", "ID (cao đến thấp)"),
    (
        "Only cards you have on your account",
        "Chỉ những thẻ bạn sở hữu trong tài khoản",
    ),
    ("Include upcoming", "Gồm thẻ sắp ra"),
    (
        "Show cards uma.guide lists ahead of their Global release",
        "Hiện các thẻ uma.guide liệt kê trước ngày ra bản Global",
    ),
    (
        "Loading local game catalog…",
        "Đang nạp danh mục game cục bộ…",
    ),
    ("Try again", "Thử lại"),
    (
        "Local catalog worker stopped.",
        "Tiến trình nạp danh mục game cục bộ đã dừng.",
    ),
    (
        "No local game folder configured in Settings → Game audio.",
        "Chưa thiết lập thư mục game cục bộ trong Cài đặt → Âm thanh game.",
    ),
    ("Showing {} of {} cards", "Hiển thị {} / {} thẻ"),
    ("Downloaded {} / {}", "Đã tải {} / {}"),
    ("Downloading {}…", "Đang tải {}…"),
    ("🔄 Fetch missing art", "🔄 Tải ảnh còn thiếu"),
    (
        "Download every missing card picture from uma.guide",
        "Tải toàn bộ ảnh thẻ còn thiếu từ uma.guide",
    ),
    (
        "Every card picture is already downloaded.",
        "Mọi ảnh thẻ đã được tải về.",
    ),
    (
        "Downloading missing card pictures in the background…",
        "Đang tải các ảnh thẻ còn thiếu ở chế độ nền…",
    ),
    (
        "Local game catalog: {} cards",
        "Danh mục game cục bộ: {} thẻ",
    ),
    ("LB{}", "LB{}"),
    ("Owned · LB{}", "Đã có · LB{}"),
    (
        "{} {} [{}]\n{} · released {}\n{}\nClick for the full preview",
        "{} {} [{}]\n{} · phát hành {}\n{}\nBấm để xem bản xem trước đầy đủ",
    ),
    ("Card preview", "Xem trước thẻ"),
    ("Owned · LB{} · Lv {}", "Đã có · LB{} · Lv {}"),
    ("Card ID {}", "ID thẻ {}"),
    ("📋 Copy card name", "📋 Sao chép tên thẻ"),
    ("➕ Add / Edit in Roster", "➕ Thêm / Sửa trong roster"),
    (
        "Open the Add cards dialog with this card preselected",
        "Mở hộp thoại Thêm thẻ với thẻ này được chọn sẵn",
    ),
    (
        "This card isn't in the Global knowledge base yet",
        "Thẻ này chưa có trong dữ liệu Global",
    ),
    ("🃏 View in Support Cards", "🃏 Xem trong Support cards"),
    ("Previous card (←)", "Thẻ trước (←)"),
    ("Next card (→)", "Thẻ sau (→)"),
    ("Copied card name.", "Đã sao chép tên thẻ."),
    (
        "Switch tabs: Home, Collection, Card gallery, Career, Ask, Music, Live",
        "Chuyển tab: Trang chủ, Bộ sưu tập, Ảnh thẻ, Career, Hỏi đáp, Music, Live",
    ),
    (
        "Switch tabs: Home, Collection, Card gallery, Career, Ask, Music",
        "Chuyển tab: Trang chủ, Bộ sưu tập, Ảnh thẻ, Career, Hỏi đáp, Music",
    ),
    (
        "Switch tabs: Home, Collection, Card gallery, Career, Ask, Live",
        "Chuyển tab: Trang chủ, Bộ sưu tập, Ảnh thẻ, Career, Hỏi đáp, Live",
    ),
    (
        "Switch tabs: Home, Collection, Card gallery, Career, Ask",
        "Chuyển tab: Trang chủ, Bộ sưu tập, Ảnh thẻ, Career, Hỏi đáp",
    ),
    ("🖼 Card gallery", "🖼 Ảnh thẻ"),
    (
        "Show or hide the Card gallery tab",
        "Hiện hoặc ẩn tab Ảnh thẻ",
    ),
    ("the Card gallery", "Ảnh thẻ"),
    ("Open Card gallery", "Mở Ảnh thẻ"),
    // Google Gemini API model catalog (Phase 4).
    ("Active", "Đang hoạt động"),
    ("Preview", "Xem trước"),
    ("Deprecated", "Đã lỗi thời"),
    ("Retired", "Đã ngừng"),
    ("Specialized", "Chuyên dụng"),
    ("Deprecated → {}", "Lỗi thời → {}"),
    ("Specialized · {}", "Chuyên dụng · {}"),
    ("Live from your key", "Từ key của bạn"),
    ("Live API", "Live API"),
    ("Decisions API", "Decisions API"),
    ("Audio", "Âm thanh"),
    ("TTS", "TTS"),
    ("Embeddings", "Embeddings"),
    ("Computer use", "Điều khiển máy tính"),
    ("Other API", "API khác"),
    ("Gemini 4 & Helium", "Gemini 4 & Helium"),
    ("Gemini 4", "Gemini 4"),
    ("Gemini 3", "Gemini 3"),
    ("Gemini 2.5", "Gemini 2.5"),
    ("Gemini 2.0 (legacy)", "Gemini 2.0 (cũ)"),
    ("Gemini 1.x (legacy)", "Gemini 1.x (cũ)"),
    (
        "⚠ This model is deprecated (since {}).",
        "⚠ Model này đã lỗi thời (từ {}).",
    ),
    (
        "Google automatically routes requests to {}.",
        "Google tự động chuyển request sang {}.",
    ),
    (
        "Google recommends switching to {}.",
        "Google khuyên chuyển sang {}.",
    ),
    ("Switch to {}", "Chuyển sang {}"),
    (
        "⛔ This model was shut down in {} and no longer works on the Google API (HTTP 404).",
        "⛔ Model này đã ngừng hoạt động từ {} và không còn dùng được trên Google API (HTTP 404).",
    ),
    (
        "{} was shut down in {} and no longer works on the Google API (HTTP 404). Switch to {} in Settings → AI assistant.",
        "{} đã ngừng hoạt động từ {} và không còn dùng được trên Google API (HTTP 404). Chuyển sang {} trong Cài đặt → Trợ lý AI.",
    ),
    (
        "All Google Gemini API models",
        "Tất cả model Google Gemini API",
    ),
    (
        "Synced with your API key ({} models)",
        "Đã đồng bộ với key của bạn ({} model)",
    ),
    (
        "Showing Dec 20, 2026 reference list — verify your key to sync live availability",
        "Đang hiện danh mục tham chiếu 20/12/2026 — kiểm tra key để đồng bộ tình trạng thực tế",
    ),
    ("🔍 Search model name or ID", "🔍 Tìm tên model hoặc ID"),
    (
        "No models match the search or filter.",
        "Không có model nào khớp tìm kiếm hoặc bộ lọc.",
    ),
    (
        "Context: {} in · {} out tokens",
        "Ngữ cảnh: {} vào · {} ra token",
    ),
    ("Context: {} input tokens", "Ngữ cảnh: {} token vào"),
    (
        "Deprecated since {} · auto-routes to {}",
        "Lỗi thời từ {} · tự động chuyển sang {}",
    ),
    (
        "Deprecated since {} · replacement: {}",
        "Lỗi thời từ {} · thay thế: {}",
    ),
    ("Shut down {} · use {}", "Ngừng hoạt động {} · dùng {}"),
    ("Non-chat API: {}", "API không phải chat: {}"),
    // Phase 3: Limit Break ("hột" / 0LB–MLB) & Umamusume Stars/Potential preview
    (
        "Click a diamond to set limit break (0LB–MLB)",
        "Nhấn vào viên kim cương để chọn Limit Break (0LB–MLB)",
    ),
    ("Unowned", "Chưa sở hữu"),
    (
        "Click the diamonds on this card to preview What-If LB.",
        "Nhấn các viên kim cương trên thẻ này để xem thử What-If LB.",
    ),
    (
        "Borrowed from a friend · {} · Lv {}",
        "Mượn từ bạn bè · {} · Lv {}",
    ),
    ("Owned · {} · Lv {}", "Đã sở hữu · {} · Lv {}"),
    ("Not owned · {} · Lv {}", "Chưa sở hữu · {} · Lv {}"),
    (
        "Unique effect (Lv {}+): {}",
        "Hiệu ứng riêng (từ Lv {}): {}",
    ),
    (
        "Unique effect locked until Lv {}",
        "Hiệu ứng riêng khóa đến Lv {}",
    ),
    ("Preview LB", "Xem thử LB"),
    (
        "Return to your owned LB and level",
        "Quay về LB và cấp độ bạn đang sở hữu",
    ),
    ("Preview {} · Lv {}", "Xem thử {} · Lv {}"),
    ("{} · Lv {} (MLB Lv {})", "{} · Lv {} (MLB Lv {})"),
    ("{} · Lv {}", "{} · Lv {}"),
    (
        "Limit Break & Support effects",
        "Limit Break & Hiệu ứng Support",
    ),
    ("Lv", "Lv"),
    ("↺ Reset to owned", "↺ Về mức sở hữu"),
    ("— (Lv {})", "— (Lv {})"),
    (
        "Unique effect active at previewed LB (Lv {}+).",
        "Hiệu ứng riêng đã mở ở mức LB đang xem thử (từ Lv {}).",
    ),
    (
        "Unique effect is locked at previewed LB (unlocks at Lv {}).",
        "Hiệu ứng riêng đang khóa ở mức LB xem thử (mở ở Lv {}).",
    ),
    (
        "Preview skills unlocked at this Potential level",
        "Xem thử các skill mở khóa ở mức Potential này",
    ),
    ("Owned · P{}", "Đã sở hữu · P{}"),
    ("🤝 Friend · {} · Lv {}", "🤝 Bạn bè · {} · Lv {}"),
    ("(MLB Lv {})", "(MLB Lv {})"),
    ("Friend LB", "LB thẻ mượn"),
    ("Unowned LB", "LB chưa sở hữu"),
    ("↺ Reset LB", "↺ Đặt lại LB"),
    (
        "Restore all slots to their original LB and re-evaluate",
        "Khôi phục LB gốc của mọi ô và đánh giá lại",
    ),
    (
        "umas.json stores default-star base stats; higher star upgrades are not extrapolated.",
        "umas.json lưu chỉ số gốc ở mức sao mặc định; không tự suy đoán chỉ số khi nâng sao.",
    ),
    ("Non-chat API", "API không phải chat"),
    ("Live on your key", "Có trên key của bạn"),
    ("Not returned by your key", "Không có trên key của bạn"),
    ("Selected", "Đang chọn"),
    ("Use", "Dùng"),
    ("Unavailable", "Không khả dụng"),
    ("{} / {}", "{} / {}"),
    // Phase 3: Card preview skill hint columns, localized skill tooltips and suitable umamusume.
    ("From skill hint", "Từ skill hint"),
    ("From card event", "Từ sự kiện card"),
    ("✔ Benefits", "✔ Có lợi"),
    ("⚡ Rival debuffs", "⚡ Debuff đối thủ"),
    ("⚠ Drawbacks / Trade-offs", "⚠ Bất lợi / Đánh đổi"),
    ("• No self-drawbacks", "• Không có bất lợi cho bản thân"),
    ("When it triggers", "Khi kích hoạt"),
    (
        "Click to open this skill in Collection → Skills",
        "Bấm để mở skill này trong Bộ sưu tập → Skill",
    ),
    ("Duration: {} s per 1000 m", "Thời lượng: {} s mỗi 1000 m"),
    ("Cooldown: {} s", "Hồi chiêu: {} s"),
    (
        "Wit check: activation depends partly on Wit",
        "Kiểm tra Wit: việc kích hoạt phụ thuộc một phần vào Wit",
    ),
    (
        "Raises Target Speed by {} m/s",
        "Tăng Target Speed thêm {} m/s",
    ),
    (
        "Lowers own Target Speed by {} m/s",
        "Giảm Target Speed của bản thân {} m/s",
    ),
    (
        "Slows rivals' Target Speed by {} m/s",
        "Làm chậm Target Speed của đối thủ {} m/s",
    ),
    (
        "Raises rivals' Target Speed by {} m/s",
        "Tăng Target Speed cho đối thủ {} m/s",
    ),
    (
        "Raises Acceleration by {} m/s²",
        "Tăng Acceleration thêm {} m/s²",
    ),
    (
        "Lowers own Acceleration by {} m/s²",
        "Giảm Acceleration của bản thân {} m/s²",
    ),
    (
        "Lowers rivals' Acceleration by {} m/s²",
        "Giảm Acceleration của đối thủ {} m/s²",
    ),
    (
        "Raises rivals' Acceleration by {} m/s²",
        "Tăng Acceleration cho đối thủ {} m/s²",
    ),
    ("Restores {}% HP", "Hồi {}% HP"),
    ("Drains own HP by {}%", "Tiêu hao {}% HP của bản thân"),
    ("Drains rivals' HP by {}%", "Tiêu hao {}% HP của đối thủ"),
    ("Restores rivals' HP by {}%", "Hồi {}% HP cho đối thủ"),
    ("Raises {} by {}", "Tăng {} thêm {}"),
    ("Lowers own {} by {}", "Giảm {} của bản thân {}"),
    ("Lowers rivals' {} by {}", "Giảm {} của đối thủ {}"),
    ("Raises rivals' {} by {}", "Tăng {} cho đối thủ {}"),
    (
        "Raises Current Speed by {} m/s",
        "Tăng Current Speed thêm {} m/s",
    ),
    (
        "Lowers own Current Speed by {} m/s",
        "Giảm Current Speed của bản thân {} m/s",
    ),
    (
        "Lowers rivals' Current Speed by {} m/s",
        "Giảm Current Speed của đối thủ {} m/s",
    ),
    (
        "Raises rivals' Current Speed by {} m/s",
        "Tăng Current Speed cho đối thủ {} m/s",
    ),
    (
        "Raises Current Speed Surge by {} m/s",
        "Tăng Current Speed Surge thêm {} m/s",
    ),
    (
        "Lowers own Current Speed Surge by {} m/s",
        "Giảm Current Speed Surge của bản thân {} m/s",
    ),
    (
        "Lowers rivals' Current Speed Surge by {} m/s",
        "Giảm Current Speed Surge của đối thủ {} m/s",
    ),
    (
        "Raises rivals' Current Speed Surge by {} m/s",
        "Tăng Current Speed Surge cho đối thủ {} m/s",
    ),
    ("Faster lane changes (+{}%)", "Đổi làn nhanh hơn (+{}%)"),
    (
        "Slows own lane changes ({}%)",
        "Giảm tốc độ đổi làn của bản thân ({}%)",
    ),
    (
        "Slows rivals' lane changes ({}%)",
        "Giảm tốc độ đổi làn của đối thủ ({}%)",
    ),
    (
        "Speeds up rivals' lane changes (+{}%)",
        "Tăng tốc độ đổi làn cho đối thủ (+{}%)",
    ),
    (
        "Narrows rivals' vision (-{})",
        "Thu hẹp tầm nhìn đối thủ (-{})",
    ),
    (
        "Widens rivals' field of view (+{})",
        "Mở rộng tầm nhìn cho đối thủ (+{})",
    ),
    ("Wider field of view (+{})", "Mở rộng tầm nhìn (+{})"),
    (
        "Narrows own field of view (-{})",
        "Thu hẹp tầm nhìn bản thân (-{})",
    ),
    (
        "Slows rivals' start reaction (+{}%)",
        "Làm chậm phản xạ xuất phát của đối thủ (+{}%)",
    ),
    (
        "Speeds up rivals' start reaction ({}%)",
        "Tăng tốc phản xạ xuất phát cho đối thủ ({}%)",
    ),
    (
        "Faster start reaction ({}%)",
        "Phản xạ xuất phát nhanh hơn ({}%)",
    ),
    (
        "Slower start reaction (+{}%)",
        "Phản xạ xuất phát chậm hơn (+{}%)",
    ),
    (
        "Delays rivals' start by +{} s",
        "Làm đối thủ xuất phát trễ +{} s",
    ),
    (
        "Reduces rivals' start delay ({} s)",
        "Giảm độ trễ xuất phát của đối thủ ({} s)",
    ),
    (
        "Fixes start delay (+{} s)",
        "Cố định độ trễ xuất phát (+{} s)",
    ),
    (
        "Shortens start delay ({} s)",
        "Giảm độ trễ xuất phát ({} s)",
    ),
    (
        "Makes rivals more likely to rush (+{}%)",
        "Khiến đối thủ dễ bị Rushed hơn (+{}%)",
    ),
    (
        "Lowers rivals' Rushed chance by {}%",
        "Giảm tỉ lệ Rushed của đối thủ {}%",
    ),
    ("Lowers Rushed chance by {}%", "Giảm tỉ lệ Rushed {}%"),
    ("Raises Rushed chance by {}%", "Tăng tỉ lệ Rushed {}%"),
    (
        "Extends rivals' Rushed time by {} s",
        "Kéo dài thời gian Rushed của đối thủ thêm {} s",
    ),
    (
        "Shortens rivals' Rushed time by {} s",
        "Rút ngắn thời gian Rushed của đối thủ {} s",
    ),
    (
        "Extends own Rushed time by {} s",
        "Kéo dài thời gian Rushed của bản thân thêm {} s",
    ),
    (
        "Shortens own Rushed time by {} s",
        "Rút ngắn thời gian Rushed của bản thân {} s",
    ),
    ("Racing Carnival bonus +{}", "Thưởng Racing Carnival +{}"),
    ("Activates {} rare skill(s)", "Kích hoạt {} skill hiếm"),
    (
        "Easier to avoid being surrounded (+{})",
        "Dễ tránh bị vây hơn (+{})",
    ),
    ("All stats +{}", "Tất cả chỉ số +{}"),
    (
        "Runaway: a very aggressive strategy that drains HP much faster",
        "Runaway: chiến thuật rất hung hãn, tiêu hao HP nhanh hơn nhiều",
    ),
    ("Always", "Luôn luôn"),
    ("Right-handed course (CW)", "Đường đua thuận tay phải (CW)"),
    ("Left-handed course (CCW)", "Đường đua thuận tay trái (CCW)"),
    ("Sakura season", "Mùa Sakura"),
    ("{} or later", "{} trở về sau"),
    ("{} or earlier", "{} trở về trước"),
    ("After {}", "Sau {}"),
    ("Before {}", "Trước {}"),
    ("{} (random)", "{} (ngẫu nhiên)"),
    ("{} latter half (random)", "{} nửa sau (ngẫu nhiên)"),
    ("{} first half (random)", "{} nửa đầu (ngẫu nhiên)"),
    ("Last Spurt (phase)", "Last Spurt (giai đoạn)"),
    ("Not in a corner", "Không ở góc cua"),
    ("In a corner", "Ở góc cua"),
    ("Corner {}", "Góc cua {}"),
    ("In corner (random)", "Ở góc cua (ngẫu nhiên)"),
    ("Any corner", "Mọi góc cua"),
    ("On a straight (random)", "Trên đường thẳng (ngẫu nhiên)"),
    (
        "Not the final corner/straight",
        "Không phải góc cua/đường thẳng cuối",
    ),
    ("Final corner/straight", "Góc cua/đường thẳng cuối"),
    ("Final corner (random)", "Góc cua cuối (ngẫu nhiên)"),
    ("Final corner latter half", "Nửa sau góc cua cuối"),
    ("On back straight", "Ở đường thẳng phía sau"),
    ("Arrived at final straight", "Tới đường thẳng cuối"),
    ("Final straight (random)", "Đường thẳng cuối (ngẫu nhiên)"),
    ("Last spurt (mode)", "Last spurt (chế độ)"),
    ("Position {}", "Thứ hạng {}"),
    ("Position ≥{}", "Thứ hạng ≥{}"),
    ("Position >{}", "Thứ hạng >{}"),
    ("Position ≤{}", "Thứ hạng ≤{}"),
    ("Position <{}", "Thứ hạng <{}"),
    ("In leading {}%", "Trong nhóm đầu {}%"),
    ("In leading <{}%", "Trong nhóm đầu <{}%"),
    ("In trailing {}%", "Trong nhóm cuối {}%"),
    ("In trailing <{}%", "Trong nhóm cuối <{}%"),
    ("Not overtaking", "Không vượt qua đối thủ"),
    ("Overtook a rival", "Vượt qua đối thủ"),
    ("At {}% of the race", "Ở {}% cự ly"),
    ("After {}% of the race", "Sau {}% cự ly"),
    ("Before {}% of the race", "Trước {}% cự ly"),
    (
        "After {}% of the race (random)",
        "Sau {}% cự ly (ngẫu nhiên)",
    ),
    ("Remaining distance {} m", "Còn {} m"),
    ("Remaining distance ≥{} m", "Còn ≥{} m"),
    ("Remaining distance >{} m", "Còn >{} m"),
    ("Remaining distance ≤{} m", "Còn ≤{} m"),
    ("Remaining distance <{} m", "Còn <{} m"),
    ("{} s passed", "Đã qua {} giây"),
    ("HP {}%", "HP {}%"),
    ("HP ≥{}%", "HP ≥{}%"),
    ("HP ≤{}%", "HP ≤{}%"),
    ("Not surrounded", "Không bị vây quanh"),
    ("Surrounded", "Bị vây quanh"),
    ("Not a bad start", "Không xuất phát kém"),
    ("Bad start", "Xuất phát kém"),
    ("Non-core distance", "Cự ly không chuẩn"),
    ("Core distance", "Cự ly chuẩn"),
    ("and", "và"),
    ("or", "hoặc"),
    ("Alternative activation: {}", "Kích hoạt thay thế: {}"),
    ("Suitable Umamusume", "Umamusume phù hợp"),
    ("Only umas you own", "Chỉ uma bạn sở hữu"),
    (
        "No suitable trainees found.",
        "Không tìm thấy trainee phù hợp.",
    ),
    ("Owned", "Đã sở hữu"),
    (
        "Community meta: opinion, not game data",
        "Meta cộng đồng: ý kiến, không phải dữ liệu game",
    ),
    (
        "Click to open this uma in Collection → Umas",
        "Bấm để mở uma này trong Bộ sưu tập → Uma",
    ),
    (
        "Community meta: {} {} {} · {} ({})",
        "Meta cộng đồng: {} {} {} · {} ({})",
    ),
    (
        "Skill hints: {} fit her aptitudes",
        "Skill hint: {} phù hợp với aptitude của cô ấy",
    ),
    ("Skill hints: {} fit ({})", "Skill hint: {} phù hợp ({})"),
    ("Growth: {} +{}%", "Tăng trưởng: {} +{}%"),
    (
        "{} card fits her {} aptitudes",
        "Card {} phù hợp với aptitude {}",
    ),
    (
        "Scenario-linked character in {}",
        "Nhân vật liên kết scenario trong {}",
    ),
    (
        "Scenario-linked card in {}",
        "Card liên kết scenario trong {}",
    ),
    (
        "Flexible trainee across distances and styles",
        "Trainee linh hoạt ở nhiều cự ly và style",
    ),
    // Plan Phase 2: natural skill descriptions, effect breakdowns and activation conditions.
    ("Speed Boost", "Tăng Speed"),
    ("Acceleration", "Tăng tốc"),
    ("Passive", "Nội tại"),
    ("Debuff", "Debuff"),
    ("Lane Effect", "Hiệu ứng làn"),
    ("Vision", "Tầm nhìn"),
    ("Gold", "Vàng"),
    ("Inherited unique", "Unique kế thừa"),
    ("Evolved", "Tiến hóa"),
    ("Opening leg", "Chặng đầu"),
    ("Last Spurt (phase)", "Last Spurt"),
    ("Sakura season", "Mùa Sakura"),
    ("Target Speed", "Tốc độ mục tiêu"),
    ("Current Speed", "Tốc độ hiện tại"),
    ("Current Speed Surge", "Bứt tốc tức thì"),
    ("Acceleration effect", "Gia tốc"),
    ("HP recovery", "Hồi HP"),
    ("Lane change speed", "Chuyển làn"),
    ("Field of view", "Tầm nhìn"),
    ("Start reaction", "Phản xạ xuất phát"),
    ("Start delay", "Độ trễ xuất phát"),
    ("Rushed chance", "Tỉ lệ Rushed"),
    ("Rushed duration", "Thời gian Rushed"),
    ("Racing Carnival bonus", "Thưởng Racing Carnival"),
    ("Rare skill activations", "Kích hoạt skill hiếm"),
    ("Avoid surrounded", "Tránh bị vây"),
    ("All stats", "Mọi chỉ số"),
    ("No effect", "Không có hiệu ứng"),
    ("Rivals: {}", "Đối thủ: {}"),
    ("{} {} m/s", "{} {} m/s"),
    ("{} {} m/s²", "{} {} m/s²"),
    ("{} {} s", "{} {} s"),
    ("{} {}%", "{} {}%"),
    ("{} {}", "{} {}"),
    ("{0} · When: {1}", "{0} · Khi: {1}"),
    ("Or: {}", "Hoặc: {}"),
    ("After: {}", "Sau khi: {}"),
    ("after {}", "sau khi {}"),
    ("or {}", "hoặc {}"),
    ("Original in-game text (EN)", "Mô tả gốc trong game (EN)"),
    (
        "When it triggers, from its activation conditions. Hover a cell for all of it.",
        "Khi nào kích hoạt, theo điều kiện kích hoạt của skill. Rê chuột lên ô để xem đầy đủ.",
    ),
    ("Whether it triggers depends partly on Wit", "Việc kích hoạt một phần phụ thuộc vào Wit"),
    ("G1", "G1"),
    ("G2", "G2"),
    ("G3", "G3"),
    ("OP", "OP"),
    ("Pre-OP", "Pre-OP"),
    ("grade {}", "cấp {}"),
    ("in a {} race", "trong cuộc đua {}"),
    ("Dirt graded race", "cuộc đua Dirt có phân hạng"),
    ("not a Dirt graded race", "không phải cuộc đua Dirt có phân hạng"),
    ("standard distance", "cự ly chuẩn"),
    ("non-standard distance", "không phải cự ly chuẩn"),
    ("at night", "vào ban đêm"),
    ("at midday", "vào buổi trưa"),
    ("in the evening", "vào buổi tối"),
    ("in the morning", "vào buổi sáng"),
    ("spring season", "mùa xuân"),
    ("summer season", "mùa hè"),
    ("autumn season", "mùa thu"),
    ("winter season", "mùa đông"),
    ("very bad", "rất tệ"),
    ("bad", "tệ"),
    ("normal", "bình thường"),
    ("good", "tốt"),
    ("great", "rất tốt"),
    ("motivation {} or higher", "tâm trạng từ {} trở lên"),
    ("{} ground", "tình trạng mặt sân {}"),
    ("{} weather", "thời tiết {}"),
    ("{} is in the race", "{} có mặt trong cuộc đua"),
    ("base Power {}", "Power gốc {}"),
    ("base Speed {}", "Speed gốc {}"),
    ("base Stamina {}", "Stamina gốc {}"),
    ("base Guts {}", "Guts gốc {}"),
    ("base Wit {}", "Wit gốc {}"),
    ("{} corners on the course", "đường đua có {} khúc cua"),
    ("{} m course", "cự ly {} m"),
    ("a rival is visible", "có đối thủ trong tầm mắt"),
    ("HP just hit zero", "HP vừa về 0"),
    ("skill {} was used", "đã dùng skill {}"),
    ("special race condition", "điều kiện đua đặc biệt"),
    ("opening leg", "chặng đầu"),
    ("middle leg", "chặng giữa"),
    ("final leg", "chặng cuối"),
    ("last spurt phase", "Last Spurt"),
    ("phase {}", "chặng {}"),
    ("the {0}", "{0}"),
    ("the {0} or later", "từ {0} trở đi"),
    ("the {0} or earlier", "từ {0} trở về trước"),
    ("after the {0}", "sau {0}"),
    ("before the {0}", "trước {0}"),
    ("any phase except the {0}", "mọi chặng trừ {0}"),
    ("in the {}", "ở {}"),
    ("after the {}", "sau {}"),
    ("from the {} onward", "từ {} trở đi"),
    ("before the {}", "trước {}"),
    ("up to the {}", "từ {} trở về trước"),
    ("not in the {}", "không ở {}"),
    ("first half of the {} (random)", "nửa đầu {} (ngẫu nhiên)"),
    ("second half of the {} (random)", "nửa sau {} (ngẫu nhiên)"),
    ("first quarter of the {} (random)", "một phần tư đầu {} (ngẫu nhiên)"),
    (
        "at a corner in the {} (random)",
        "tại một khúc cua trong {} (ngẫu nhiên)",
    ),
    (
        "on a straight in the first half of the {} (random)",
        "trên một đoạn thẳng ở nửa đầu {} (ngẫu nhiên)",
    ),
    (
        "on a straight in the second half of the {} (random)",
        "trên một đoạn thẳng ở nửa sau {} (ngẫu nhiên)",
    ),
    (
        "on a straight in the {} (random)",
        "trên một đoạn thẳng trong {} (ngẫu nhiên)",
    ),
    ("at a corner in {0}", "tại khúc cua {0}"),
    ("on a straight in {0}", "trên đoạn thẳng {0}"),
    ("as {}", "khi chạy {}"),
    ("{0} distance", "cự ly {0}"),
    ("not {0} distance", "không phải cự ly {0}"),
    ("{0} surface", "mặt sân {0}"),
    ("not {0} surface", "không phải mặt sân {0}"),
    ("at {}", "tại {}"),
    ("right-handed course (CW)", "đường đua thuận tay phải (CW)"),
    ("left-handed course (CCW)", "đường đua thuận tay trái (CCW)"),
    ("not in a corner", "không ở khúc cua"),
    ("in a corner", "ở khúc cua"),
    ("at corner {}", "tại khúc cua thứ {}"),
    ("not at corner {}", "không ở khúc cua thứ {}"),
    ("at corner (random)", "tại một khúc cua (ngẫu nhiên)"),
    ("at any corner", "tại bất kỳ khúc cua nào"),
    ("on a straight (random)", "trên một đoạn thẳng (ngẫu nhiên)"),
    ("before the final corner/straight", "trước khúc cua/đoạn thẳng cuối"),
    ("at the final corner/straight", "tại khúc cua/đoạn thẳng cuối"),
    ("at the final corner (random)", "tại khúc cua cuối (ngẫu nhiên)"),
    ("second half of the final corner", "nửa sau khúc cua cuối"),
    ("on the back straight", "trên đoạn thẳng phía sau"),
    ("on straight type {}", "trên đoạn thẳng loại {}"),
    ("just entered the final straight", "vừa vào đoạn thẳng về đích"),
    ("has not entered the final straight", "chưa vào đoạn thẳng về đích"),
    ("on the final straight (random)", "trên đoạn thẳng về đích (ngẫu nhiên)"),
    ("on the final straight", "trên đoạn thẳng về đích"),
    ("on the final corner", "tại khúc cua cuối"),
    (
        "on a straight before the final corner",
        "trên đoạn thẳng trước khúc cua cuối",
    ),
    (
        "in a corner before the final corner",
        "tại khúc cua trước khúc cua cuối",
    ),
    ("in Last Spurt", "đang ở Last Spurt"),
    ("not in Last Spurt", "chưa ở Last Spurt"),
    ("Last spurt endurance good", "Last Spurt đủ sức bền"),
    ("Last spurt endurance poor", "Last Spurt không đủ sức bền"),
    ("always active", "luôn có hiệu lực"),
    ("in position {}", "đang ở vị trí thứ {}"),
    ("in position {} or worse", "đang xếp thứ {} trở đi"),
    ("in the top {}", "trong top {}"),
    ("not in position {}", "không ở vị trí thứ {}"),
    ("in the top {}% of the field", "trong nhóm top {}% đoàn đua"),
    (
        "in the top under {}% of the field",
        "trong nhóm top dưới {}% đoàn đua",
    ),
    ("in the bottom {}% of the field", "trong nhóm cuối {}% đoàn đua"),
    (
        "in the bottom under {}% of the field",
        "trong nhóm cuối dưới {}% đoàn đua",
    ),
    ("not in the top {}% of the field", "không ở nhóm top {}% đoàn đua"),
    ("in positions {0}–{1}", "đang ở hạng {0}–{1}"),
    (
        "in the top {0}%–{1}% of the field",
        "trong nhóm top {0}%–{1}% đoàn đua",
    ),
    ("stayed in the top {}% of the field", "duy trì trong nhóm top {}% đoàn đua"),
    (
        "stayed in the bottom {}% of the field",
        "duy trì trong nhóm cuối {}% đoàn đua",
    ),
    ("favorite rank {}", "hạng yêu thích {}"),
    ("starting gate {}", "cổng xuất phát {}"),
    ("{}% random chance", "tỉ lệ ngẫu nhiên {}%"),
    (
        "{}% of rivals share your running style",
        "có {}% đối thủ cùng running style",
    ),
    ("{} rivals share your running style", "có {} đối thủ cùng running style"),
    (
        "the favorite shares your running style",
        "đối thủ được yêu thích nhất cùng running style",
    ),
    (
        "the favorite has a different running style",
        "đối thủ được yêu thích nhất khác running style",
    ),
    ("{} other {} in the race", "có {} {} khác trong cuộc đua"),
    ("{} Rushed {} rivals", "có {} đối thủ {} đang bị Rushed"),
    ("{} times Rushed as {}", "bị Rushed {} lần khi chạy {}"),
    ("{} Rushed rivals behind", "có {} đối thủ phía sau đang bị Rushed"),
    ("{} Rushed rivals ahead", "có {} đối thủ phía trước đang bị Rushed"),
    (
        "{} times Rushed with a rival behind",
        "bị Rushed {} lần với đối thủ phía sau",
    ),
    (
        "{} times Rushed with a rival ahead",
        "bị Rushed {} lần với đối thủ phía trước",
    ),
    ("Rushed", "đang bị Rushed"),
    ("not Rushed", "không bị Rushed"),
    ("Rushed {} times", "bị Rushed {} lần"),
    ("at {}% of the race", "ở {}% quãng đường"),
    ("after {}% of the race", "sau {}% quãng đường"),
    ("before {}% of the race", "trước {}% quãng đường"),
    ("not at {}% of the race", "không ở {}% quãng đường"),
    ("after {}% of the race (random)", "sau {}% quãng đường (ngẫu nhiên)"),
    ("from {0}% to {1}% of the race", "từ {0}% đến {1}% quãng đường"),
    ("{} m remaining", "còn {} m"),
    ("{} m or less remaining", "còn ≤{} m"),
    ("less than {} m remaining", "còn <{} m"),
    ("{} m or more remaining", "còn ≥{} m"),
    ("more than {} m remaining", "còn >{} m"),
    ("not at {} m remaining", "không ở mốc còn {} m"),
    ("{} m remaining (player)", "còn {} m (người chơi)"),
    ("{} m or less remaining (player)", "còn ≤{} m (người chơi)"),
    ("less than {} m remaining (player)", "còn <{} m (người chơi)"),
    ("{} m or more remaining (player)", "còn ≥{} m (người chơi)"),
    ("more than {} m remaining (player)", "còn >{} m (người chơi)"),
    (
        "not at {} m remaining (player)",
        "không ở mốc còn {} m (người chơi)",
    ),
    ("between {0} m and {1} m remaining", "còn từ {0} m đến {1} m"),
    (
        "between {0} m and {1} m remaining (player)",
        "còn từ {0} m đến {1} m (người chơi)",
    ),
    ("{} s passed", "đã qua {} giây"),
    ("at {}% HP", "ở {}% HP"),
    ("HP {}% or less", "HP ≤{}%"),
    ("HP {}% or more", "HP ≥{}%"),
    ("HP not at {}%", "HP khác {}%"),
    ("HP between {0}% and {1}%", "HP từ {0}% đến {1}%"),
    ("overtaking a rival", "đang vượt qua đối thủ"),
    ("not overtaking", "không vượt qua đối thủ"),
    ("just overtook a rival", "vừa vượt qua đối thủ"),
    ("just got overtaken", "vừa bị đối thủ vượt qua"),
    ("position changed {}", "thay đổi thứ hạng {}"),
    (
        "overtook at least {} rivals in the final leg",
        "vượt ít nhất {} đối thủ ở chặng cuối",
    ),
    (
        "overtook at least {} rivals after the final corner",
        "vượt ít nhất {} đối thủ sau khúc cua cuối",
    ),
    (
        "overtook at least {} rivals in the middle leg",
        "vượt ít nhất {} đối thủ ở chặng giữa",
    ),
    (
        "targeted for overtaking for {} s",
        "đang là mục tiêu bị vượt trong {} giây",
    ),
    (
        "targeted for overtaking for {} s without advancing",
        "bị nhắm vượt trong {} giây mà không tăng hạng",
    ),
    ("blocked in front", "bị chặn phía trước"),
    ("not blocked in front", "không bị chặn phía trước"),
    (
        "blocked in front for at least {} s",
        "bị chặn phía trước liên tục ≥{} giây",
    ),
    (
        "blocked from the side for at least {} s",
        "bị chặn ở bên cạnh liên tục ≥{} giây",
    ),
    (
        "blocked from all sides for at least {} s",
        "bị chặn mọi phía liên tục ≥{} giây",
    ),
    (
        "a rival stays close ahead for at least {} s",
        "có đối thủ ngay phía trước trong ≥{} giây",
    ),
    (
        "a rival stays close behind for at least {} s",
        "có đối thủ ngay phía sau trong ≥{} giây",
    ),
    ("a rival behind on the inside", "có đối thủ phía sau ở phía trong"),
    ("no rival behind on the inside", "không có đối thủ phía sau ở phía trong"),
    ("moved closer to the rail", "vừa chuyển làn vào phía trong"),
    ("moved further from the rail", "vừa chuyển làn ra phía ngoài"),
    ("in the inner lane", "ở làn trong"),
    ("in the middle lane", "ở làn giữa"),
    ("in the outer lane", "ở làn ngoài"),
    ("in lane {}", "ở làn {}"),
    ("on flat ground", "trên đường bằng"),
    ("on an uphill", "trên dốc lên"),
    ("on a downhill", "trên dốc xuống"),
    ("on an uphill (random)", "trên dốc lên (ngẫu nhiên)"),
    ("on a downhill (random)", "trên dốc xuống (ngẫu nhiên)"),
    ("boxed in", "bị vây quanh"),
    ("not boxed in", "không bị vây quanh"),
    ("bad start", "xuất phát lỗi"),
    ("not a bad start", "xuất phát không lỗi"),
    ("any skill has activated", "đã kích hoạt bất kỳ skill nào"),
    ("no skill has activated yet", "chưa kích hoạt skill nào"),
    ("the linked skill has activated", "skill kích hoạt trước đó đã bật"),
    (
        "the linked skill has not activated",
        "skill kích hoạt trước đó chưa bật",
    ),
    ("a rival used an HP recovery skill", "đối thủ đã dùng skill hồi HP"),
    ("a rival used an advantage skill", "đối thủ đã dùng skill bất lợi"),
    (
        "within {} body lengths of the rival behind",
        "cách đối thủ phía sau ≤{} thân ngựa",
    ),
    (
        "{} body lengths from the rival behind",
        "cách đối thủ phía sau ≥{} thân ngựa",
    ),
    (
        "not within {} body lengths of the rival behind",
        "không cách đối thủ phía sau ≤{} thân ngựa",
    ),
    (
        "within {} body lengths of the rival ahead",
        "cách đối thủ phía trước ≤{} thân ngựa",
    ),
    (
        "{} body lengths behind the rival ahead",
        "cách đối thủ phía trước ≥{} thân ngựa",
    ),
    (
        "not within {} body lengths of the rival ahead",
        "không cách đối thủ phía trước ≤{} thân ngựa",
    ),
    ("within {}% of the leader", "cách người dẫn đầu ≤{}% quãng đường"),
    (
        "{}% or more behind the leader",
        "cách người dẫn đầu ≥{}% quãng đường",
    ),
    ("{}% behind the leader", "cách người dẫn đầu {}% quãng đường"),
    (
        "not within {}% of the leader",
        "không cách người dẫn đầu ≤{}% quãng đường",
    ),
    ("within {} m of the leader", "cách người dẫn đầu ≤{} m"),
    (
        "{} m or more behind the leader",
        "cách người dẫn đầu ≥{} m",
    ),
    ("{} m behind the leader", "cách người dẫn đầu {} m"),
    ("not within {} m of the leader", "không cách người dẫn đầu ≤{} m"),
    ("{} showdowns with rivals", "so kè với đối thủ {} lần"),
    ("{} nearby rivals", "có {} đối thủ ở gần"),
    ("{} rivals have this skill", "có {} đối thủ cùng skill"),
    ("used {} skills total", "đã kích hoạt {} skill"),
    ("used {} skills in the opening leg", "đã kích hoạt {} skill ở chặng đầu"),
    ("used {} skills in the middle leg", "đã kích hoạt {} skill ở chặng giữa"),
    (
        "used {} skills from the final leg",
        "đã kích hoạt {} skill từ chặng cuối trở đi",
    ),
    (
        "used {} skills in the second half",
        "đã kích hoạt {} skill ở nửa sau cuộc đua",
    ),
    ("used {} HP recovery skills", "đã kích hoạt {} skill hồi HP"),
    (
        "Raises Target Speed by {} m/s",
        "Tăng tốc độ mục tiêu thêm {} m/s",
    ),
    (
        "Lowers own Target Speed by {} m/s",
        "Giảm tốc độ mục tiêu của bản thân {} m/s",
    ),
    (
        "Slows rivals' Target Speed by {} m/s",
        "Giảm tốc độ mục tiêu của đối thủ {} m/s",
    ),
    (
        "Raises rivals' Target Speed by {} m/s",
        "Tăng tốc độ mục tiêu cho đối thủ {} m/s",
    ),
    ("Raises Acceleration by {} m/s²", "Tăng gia tốc thêm {} m/s²"),
    (
        "Lowers own Acceleration by {} m/s²",
        "Giảm gia tốc của bản thân {} m/s²",
    ),
    (
        "Lowers rivals' Acceleration by {} m/s²",
        "Giảm gia tốc của đối thủ {} m/s²",
    ),
    (
        "Raises rivals' Acceleration by {} m/s²",
        "Tăng gia tốc cho đối thủ {} m/s²",
    ),
    ("Restores {}% HP", "Hồi {}% HP"),
    ("Drains own HP by {}%", "Tiêu hao {}% HP của bản thân"),
    ("Drains rivals' HP by {}%", "Rút {}% HP của đối thủ"),
    ("Restores rivals' HP by {}%", "Hồi {}% HP cho đối thủ"),
    ("Raises {} by {}", "Tăng {} thêm {}"),
    ("Lowers own {} by {}", "Giảm {} của bản thân {}"),
    ("Lowers rivals' {} by {}", "Giảm {} của đối thủ {}"),
    ("Raises rivals' {} by {}", "Tăng {} cho đối thủ {}"),
    (
        "Raises Current Speed by {} m/s",
        "Tăng tốc độ hiện tại thêm {} m/s",
    ),
    (
        "Lowers own Current Speed by {} m/s",
        "Giảm tốc độ hiện tại của bản thân {} m/s",
    ),
    (
        "Lowers rivals' Current Speed by {} m/s",
        "Giảm tốc độ hiện tại của đối thủ {} m/s",
    ),
    (
        "Raises rivals' Current Speed by {} m/s",
        "Tăng tốc độ hiện tại cho đối thủ {} m/s",
    ),
    (
        "Raises Current Speed Surge by {} m/s",
        "Tăng bứt tốc tức thì thêm {} m/s",
    ),
    (
        "Lowers own Current Speed Surge by {} m/s",
        "Giảm bứt tốc tức thì của bản thân {} m/s",
    ),
    (
        "Lowers rivals' Current Speed Surge by {} m/s",
        "Giảm bứt tốc tức thì của đối thủ {} m/s",
    ),
    (
        "Raises rivals' Current Speed Surge by {} m/s",
        "Tăng bứt tốc tức thì cho đối thủ {} m/s",
    ),
    ("Faster lane changes (+{}%)", "Chuyển làn nhanh hơn (+{}%)"),
    (
        "Slows own lane changes ({}%)",
        "Chuyển làn của bản thân chậm hơn ({}%)",
    ),
    (
        "Slows rivals' lane changes ({}%)",
        "Chuyển làn của đối thủ chậm hơn ({}%)",
    ),
    (
        "Speeds up rivals' lane changes (+{}%)",
        "Chuyển làn của đối thủ nhanh hơn (+{}%)",
    ),
    (
        "Narrows rivals' vision (-{})",
        "Thu hẹp tầm nhìn của đối thủ (-{})",
    ),
    (
        "Widens rivals' field of view (+{})",
        "Mở rộng tầm nhìn của đối thủ (+{})",
    ),
    ("Wider field of view (+{})", "Mở rộng tầm nhìn (+{})"),
    (
        "Narrows own field of view (-{})",
        "Thu hẹp tầm nhìn của bản thân (-{})",
    ),
    (
        "Slows rivals' start reaction (+{}%)",
        "Làm đối thủ xuất phát chậm hơn (+{}%)",
    ),
    (
        "Speeds up rivals' start reaction ({}%)",
        "Làm đối thủ xuất phát nhanh hơn ({}%)",
    ),
    ("Faster start reaction ({}%)", "Xuất phát nhanh hơn ({}%)"),
    ("Slower start reaction (+{}%)", "Xuất phát chậm hơn (+{}%)"),
    (
        "Delays rivals' start by +{} s",
        "Làm đối thủ xuất phát trễ +{} giây",
    ),
    (
        "Reduces rivals' start delay ({} s)",
        "Giảm độ trễ xuất phát của đối thủ ({} giây)",
    ),
    (
        "Fixes start delay (+{} s)",
        "Cố định độ trễ xuất phát (+{} giây)",
    ),
    ("Shortens start delay ({} s)", "Giảm độ trễ xuất phát ({} giây)"),
    (
        "Makes rivals more likely to rush (+{}%)",
        "Khiến đối thủ dễ bị Rushed hơn (+{}%)",
    ),
    (
        "Lowers rivals' Rushed chance by {}%",
        "Giảm tỉ lệ bị Rushed của đối thủ {}%",
    ),
    ("Lowers Rushed chance by {}%", "Giảm tỉ lệ bị Rushed {}%"),
    ("Raises Rushed chance by {}%", "Tăng tỉ lệ bị Rushed {}%"),
    (
        "Extends rivals' Rushed time by {} s",
        "Kéo dài thời gian bị Rushed của đối thủ thêm {} giây",
    ),
    (
        "Shortens rivals' Rushed time by {} s",
        "Rút ngắn thời gian bị Rushed của đối thủ {} giây",
    ),
    (
        "Extends own Rushed time by {} s",
        "Kéo dài thời gian bị Rushed của bản thân thêm {} giây",
    ),
    (
        "Shortens own Rushed time by {} s",
        "Rút ngắn thời gian bị Rushed của bản thân {} giây",
    ),
    ("Racing Carnival bonus +{}", "Thưởng Racing Carnival +{}"),
    ("Activates {} rare skill(s)", "Kích hoạt {} skill hiếm"),
    (
        "Easier to avoid being surrounded (+{})",
        "Dễ tránh bị vây hơn (+{})",
    ),
    ("All stats +{}", "Tất cả chỉ số +{}"),
    (
        "Runaway: a very aggressive strategy that drains HP much faster",
        "Runaway: chiến thuật rất hung hãn, tiêu hao HP nhanh hơn nhiều",
    ),
    (
        "Lasts {} s per 1000 m: a race scales it by its distance ÷ 1000, as the simulator does.",
        "Kéo dài {} giây mỗi 1000 m: cuộc đua nhân theo cự ly ÷ 1000, giống như trình mô phỏng.",
    ),
    (
        "Cooldown {} s (base, before the distance scaling)",
        "Hồi chiêu {} giây (gốc, trước khi nhân theo cự ly)",
    ),
    ("Suggested {} card set(s) for {}", "Đã gợi ý {} bộ thẻ cho {}"),
    ("Recommended card sets", "Đã gợi ý bộ thẻ"),
    (
        "Applied card set to Planner",
        "Đã áp dụng bộ thẻ vào Planner",
    ),
    (
        "Applied {} to the Planner",
        "Đã áp dụng {} vào Planner",
    ),
    ("Set {} · Best Overall", "Bộ {} · Tốt nhất tổng thể"),
    ("Set {} · {} variant", "Bộ {} · biến thể {}"),
    ("Set {} · Speed/Wit Tempo", "Bộ {} · nhịp Speed/Wit"),
    (
        "Set {} · Stamina/Skill Focus",
        "Bộ {} · tập trung Stamina/Skill",
    ),
    ("Expected (simulation): {}", "Dự kiến (mô phỏng): {}"),
    ("Basis: {}", "Cơ sở: {}"),
    ("simulation", "mô phỏng"),
    ("community meta", "meta cộng đồng"),
    ("data", "dữ liệu"),
    ("📋 Apply to Planner", "📋 Áp dụng vào Planner"),
    (
        "Loads these 5 cards and the friend borrow into the working plan (undoable)",
        "Đưa 5 card này và card mượn vào kế hoạch đang làm (có thể hoàn tác)",
    ),
    ("(auto-selected)", "(tự chọn)"),
    ("+ 1 Friend", "+ 1 mượn"),
    ("🤝 Friend", "🤝 Mượn"),
    (
        "Borrowed from a friend · MLB · Lv {}",
        "Mượn từ bạn bè · MLB · Lv {}",
    ),
    (
        "Not owned · MLB · Lv {}",
        "Chưa sở hữu · MLB · Lv {}",
    ),
    ("At MLB (Lv {}): {}", "Ở MLB (Lv {}): {}"),
    ("Skill hints: {}", "Skill hint: {}"),
    ("Event skills: {}", "Skill sự kiện: {}"),
    ("Why: {}", "Vì sao: {}"),
    // Encyclopedia (Plan1 Phase 4).
    ("Encyclopedia", "Thư viện"),
    (
        "Browse every support card and Umamusume profile, with deck recommendations and the inheritance advisor.",
        "Duyệt toàn bộ support card và hồ sơ Umamusume, kèm đề xuất deck và cố vấn kế thừa.",
    ),
    (
        "Browse every support card and Umamusume profile, with Recommended decks (Beta) and Inheritance (Beta).",
        "Duyệt toàn bộ support card và hồ sơ Umamusume, kèm Deck đề xuất (Beta) và Kế thừa (Beta).",
    ),
    (
        "Recommended decks and AI deck refinement are currently in Beta. Simulation scoring, scenario heuristics, and AI suggestions are still being tuned.",
        "Deck đề xuất và tính năng tinh chỉnh deck bằng AI hiện đang trong giai đoạn Beta. Điểm mô phỏng, gợi ý theo kịch bản và đề xuất AI vẫn đang được tinh chỉnh.",
    ),
    (
        "Beta: deck rankings and AI suggestions are experimental — double-check card LB, skills, and scenario targets before training.",
        "Beta: xếp hạng deck và đề xuất AI vẫn đang thử nghiệm — hãy kiểm tra lại LB thẻ, skill và mục tiêu kịch bản trước khi train.",
    ),
    (
        "The Inheritance advisor is currently in Beta. Compatibility scoring, spark plans, and AI/uma.moe recommendations may change as data and heuristics improve.",
        "Cố vấn Kế thừa hiện đang trong giai đoạn Beta. Điểm tương thích, kế hoạch spark và đề xuất từ AI/uma.moe có thể thay đổi khi dữ liệu và thuật toán được cải thiện.",
    ),
    (
        "Beta: parent compatibility, spark plans, and AI picks are experimental and still being tuned.",
        "Beta: tương thích parent, kế hoạch spark và đề xuất AI vẫn đang thử nghiệm và tiếp tục được tinh chỉnh.",
    ),
    (
        "🧪 Recommended decks & Inheritance (Beta)",
        "🧪 Deck đề xuất & Kế thừa (Beta)",
    ),
    (
        "Recommended decks and Inheritance in the Encyclopedia are currently in Beta. Both advisors run only when you ask; simulation scoring, spark plans, and AI suggestions are still being tuned.",
        "Deck đề xuất và Kế thừa trong Thư viện hiện đang trong giai đoạn Beta. Cả hai cố vấn chỉ chạy khi bạn yêu cầu; điểm mô phỏng, kế hoạch spark và đề xuất AI vẫn đang được tinh chỉnh.",
    ),
    ("Switch tabs: Home, Collection, Encyclopedia, Career, Ask, Music, Live", "Chuyển tab: Home, Collection, Encyclopedia, Career, Ask, Music, Live"),
    ("Switch tabs: Home, Collection, Encyclopedia, Career, Ask, Music", "Chuyển tab: Home, Collection, Encyclopedia, Career, Ask, Music"),
    ("Switch tabs: Home, Collection, Encyclopedia, Career, Ask, Live", "Chuyển tab: Home, Collection, Encyclopedia, Career, Ask, Live"),
    ("Switch tabs: Home, Collection, Encyclopedia, Career, Ask", "Chuyển tab: Home, Collection, Encyclopedia, Career, Ask"),
    ("📖 Encyclopedia", "📖 Thư viện"),
    ("Show or hide the Encyclopedia tab", "Hiện hoặc ẩn tab Thư viện"),
    ("the Encyclopedia", "Thư viện"),
    ("Open Encyclopedia", "Mở Thư viện"),
    ("🃏 Support cards", "🃏 Support card"),
    ("🐴 Umamusume", "🐴 Umamusume"),
    ("Newest first", "Mới nhất trước"),
    ("Oldest first", "Cũ nhất trước"),
    ("Name (A–Z)", "Tên (A–Z)"),
    ("ID (low to high)", "ID (thấp đến cao)"),
    (
        "🔍 Search uma, outfit, ID, skill or objective (Ctrl+F)",
        "🔍 Tìm uma, outfit, ID, skill hoặc mục tiêu (Ctrl+F)",
    ),
    ("Filter", "Bộ lọc"),
    ("Owned only", "Chỉ sở hữu"),
    ("Only Umamusume you have on your account", "Chỉ những Umamusume có trên tài khoản"),
    ("Surface ≥ A", "Surface ≥ A"),
    ("Global DB", "Global DB"),
    ("Local Global", "Local Global"),
    ("Local JP", "Local JP"),
    (
        "Global profile data from uma.guide",
        "Dữ liệu hồ sơ Global từ uma.guide",
    ),
    (
        "Local Global game install (master.mdb profiles when configured)",
        "Bản cài game Global cục bộ (hồ sơ master.mdb khi đã cấu hình)",
    ),
    (
        "Local JP game install (master.mdb profiles when configured)",
        "Bản cài game JP cục bộ (hồ sơ master.mdb khi đã cấu hình)",
    ),
    (
        "Cached uma.moe resources (character, affinity, factors)",
        "Tài nguyên uma.moe đã cache (character, affinity, factors)",
    ),
    ("Distance ≥ A", "Distance ≥ A"),
    ("Style ≥ B", "Style ≥ B"),
    ("Showing {} of {} Umamusume", "Hiển thị {} / {} Umamusume"),
    (
        "uma.moe: {} characters · {} affinity pairs",
        "uma.moe: {} nhân vật · {} cặp affinity",
    ),
    (
        "uma.moe: {} characters · {} affinity pairs · {} factors (v{})",
        "uma.moe: {} nhân vật · {} cặp affinity · {} factor (v{})",
    ),
    (
        "uma.moe API candidate (score {})",
        "ứng viên từ uma.moe API (điểm {})",
    ),
    (
        "uma.moe API candidate (score {}): {}",
        "ứng viên từ uma.moe API (điểm {}): {}",
    ),
    ("uma.moe API: {}", "uma.moe API: {}"),
    ("uma.moe API", "uma.moe API"),
    ("Syncing uma.moe…", "Đang đồng bộ uma.moe…"),
    ("uma.moe data not cached yet", "Chưa có dữ liệu uma.moe trong cache"),
    ("Local master.mdb: {} profiles", "master.mdb cục bộ: {} hồ sơ"),
    ("Reading local game profiles…", "Đang đọc hồ sơ game cục bộ…"),
    ("No Umamusume match", "Không có Umamusume phù hợp"),
    ("No Umamusume match", "Không có Umamusume phù hợp"),
    ("Loosen or clear the filters.", "Nới lỏng hoặc xoá bộ lọc."),
    ("Owned · ★{} · P{}", "Sở hữu · ★{} · P{}"),
    ("Not owned", "Chưa sở hữu"),
    ("Click for the full profile", "Bấm để xem hồ sơ đầy đủ"),
    (
        "{} [{}]\nID {}\nReleased {}\n{}\nClick for the full profile",
        "{} [{}]\nID {}\nRa mắt {}\n{}\nBấm để xem hồ sơ đầy đủ",
    ),
    ("Story & lore", "Cốt truyện & tiểu sử"),
    ("Best fit", "Phù hợp nhất"),
    ("Career objectives & events", "Mục tiêu & sự kiện career"),
    ("Deck summary", "Tóm tắt deck"),
    ("Type mix", "Phân bổ loại card"),
    ("Support effects", "Hiệu ứng hỗ trợ"),
    ("Expected stats", "Chỉ số dự kiến"),
    ("Expected SP: {}", "SP dự kiến: {}"),
    ("Height", "Chiều cao"),
    ("Weight", "Cân nặng"),
    ("Birthday", "Sinh nhật"),
    ("Measurements", "Số đo"),
    ("Uma ID", "ID Uma"),
    ("Career events", "Sự kiện career"),
    ("No event data.", "Chưa có dữ liệu sự kiện."),
    ("Track, aptitudes & stats", "Đường đua, aptitude & chỉ số"),
    ("No objectives data.", "Chưa có dữ liệu mục tiêu."),
    ("Base", "Gốc"),
    ("Growth", "Tăng trưởng"),
    ("Skills", "Skill"),
    ("Unique", "Unique"),
    ("Event", "Sự kiện"),
    ("Evolved", "Tiến hoá"),
    ("Recommended decks (Aptitude ≥ B)", "Deck đề xuất (Aptitude ≥ B)"),
    (
        "Recommended deck analysis runs only when you ask. Opening an Umamusume or changing filters never runs heavy simulations or spends AI tokens automatically.",
        "Phân tích deck đề xuất chỉ chạy khi bạn yêu cầu. Mở Umamusume hoặc đổi bộ lọc không bao giờ tự chạy mô phỏng nặng hay tiêu token AI.",
    ),
    (
        "🔄 Recommend decks (AI + Deep)",
        "🔄 Đề xuất deck (AI + Deep)",
    ),
    (
        "🔄 Recommend decks (Local Deep)",
        "🔄 Đề xuất deck (Local Deep)",
    ),
    (
        "No running style with aptitude B or higher.",
        "Không có phong cách chạy nào đạt aptitude B trở lên.",
    ),
    ("Surface", "Mặt sân"),
    ("Distance", "Cự ly"),
    ("Owned cards first", "Ưu tiên card sở hữu"),
    (
        "Use only cards in your roster for the five own slots",
        "Chỉ dùng card có trong roster cho 5 slot sở hữu",
    ),
    ("Computing recommended deck…", "Đang tính deck đề xuất…"),
    ("Preparing recommended deck…", "Đang chuẩn bị deck đề xuất…"),
    ("Inheritance", "Kế thừa"),
    ("Loading profile sources…", "Đang tải nguồn hồ sơ…"),
    (
        "Waiting for the recommended deck…",
        "Đang chờ deck đề xuất…",
    ),
    (
        "🤖 AI Analysis ({} · {}) + uma.moe",
        "🤖 Phân tích AI ({} · {}) + uma.moe",
    ),
    ("⚙ Local baseline + uma.moe", "⚙ Logic cơ bản cục bộ + uma.moe"),
    ("Analyzing inheritance…", "Đang phân tích kế thừa…"),
    (
        "🔄 Fetch Inheritance (AI + uma.moe)",
        "🔄 Lấy kế thừa (AI + uma.moe)",
    ),
    (
        "🔄 Fetch Inheritance (Local + uma.moe)",
        "🔄 Lấy kế thừa (cục bộ + uma.moe)",
    ),
    (
        "Inheritance analysis runs only when you ask. Opening an Umamusume never spends AI tokens or queries uma.moe automatically.",
        "Phân tích kế thừa chỉ chạy khi bạn yêu cầu. Mở Umamusume không bao giờ tự tiêu token AI hay gọi uma.moe.",
    ),
    ("↻ Refresh", "↻ Làm mới"),
    ("🔄 Analyze with AI", "🔄 Phân tích với AI"),
    ("⚙ Add AI API / uma.moe key", "⚙ Thêm AI API / uma.moe key"),
    ("⚙ uma.moe key", "⚙ uma.moe key"),
    ("Data sources: {}", "Nguồn dữ liệu: {}"),
    ("Pair compatibility {} ({})", "Độ hợp cặp {} ({})"),
    ("No eligible parent pair found.", "Không tìm thấy cặp parent hợp lệ."),
    ("Inherited unique", "Unique thừa hưởng"),
    ("Saved parent", "Parent đã lưu"),
    ("Owned", "Sở hữu"),
    ("Recommended sparks", "Spark đề xuất"),
    ("Preparing inheritance analysis…", "Đang chuẩn bị phân tích kế thừa…"),
    ("Loaded the card set into the Planner.", "Đã nạp bộ thẻ vào Planner."),
    ("↶ Undo", "↶ Hoàn tác"),
    ("Previous Umamusume (←)", "Umamusume trước (←)"),
    ("Next Umamusume (→)", "Umamusume sau (→)"),
    ("uma.moe affinity", "affinity từ uma.moe"),
    ("master.mdb relations", "quan hệ từ master.mdb"),
    ("aptitude heuristic", "ước lượng theo aptitude"),
    ("account/parents.md", "account/parents.md"),
    ("active deck", "deck đang chọn"),
    ("AI analysis", "phân tích AI"),
    // Settings → Data and updates: uma.moe row.
    ("uma.moe API", "uma.moe API"),
    (
        "Optional key for uma.moe's inheritance API. Public versioned resources sync without a key; the key is stored only in the Windows Credential Vault (DPAPI) and never written to settings.json. Environment fallback: UMA_MOE_API_KEY.",
        "Key tuỳ chọn cho API kế thừa của uma.moe. Tài nguyên phiên bản công khai tự đồng bộ không cần key; key chỉ lưu trong Windows Credential Vault (DPAPI) và không ghi vào settings.json. Biến môi trường thay thế: UMA_MOE_API_KEY.",
    ),
    ("Paste your uma.moe API key", "Dán uma.moe API key"),
    ("💾 Save key", "💾 Lưu key"),
    (
        "Encrypt the key with DPAPI and store it in the Windows Credential Vault",
        "Mã hoá key bằng DPAPI và lưu vào Windows Credential Vault",
    ),
    (
        "Saved the uma.moe API key in the Windows Credential Vault.",
        "Đã lưu uma.moe API key vào Windows Credential Vault.",
    ),
    ("Forget saved key", "Quên key đã lưu"),
    (
        "Remove the uma.moe API key from the Windows Credential Vault",
        "Xoá uma.moe API key khỏi Windows Credential Vault",
    ),
    (
        "Forgot the saved uma.moe API key.",
        "Đã quên uma.moe API key đã lưu.",
    ),
    ("Syncing…", "Đang đồng bộ…"),
    ("🔌 Verify & Sync", "🔌 Kiểm tra & đồng bộ"),
    (
        "Fetch the versioned uma.moe resources, verify the key when set, and refresh the 24-hour cache",
        "Tải tài nguyên phiên bản uma.moe, kiểm tra key nếu có và làm mới cache 24 giờ",
    ),
    ("↻ Refresh cache stats", "↻ Làm mới thống kê cache"),
    ("Re-read the uma.moe cache size from disk", "Đọc lại dung lượng cache uma.moe từ đĩa"),
    ("🗑 Clear cache", "🗑 Xoá cache"),
    ("Delete every cached uma.moe resource file", "Xoá mọi file tài nguyên uma.moe trong cache"),
    ("Cleared the uma.moe cache.", "Đã xoá cache uma.moe."),
    ("No cached uma.moe data yet.", "Chưa có dữ liệu uma.moe trong cache."),
    ("{} cached files · {}", "{} file cache · {}"),
    (
        "Public resources (character, affinity, factors) sync without a key. The API key is optional and only used for inheritance candidate queries.",
        "Tài nguyên công khai (character, affinity, factors) tự đồng bộ không cần key. API key là tuỳ chọn và chỉ dùng cho truy vấn parent kế thừa.",
    ),
    ("🔒 From {} in the environment", "🔒 Từ {} trong môi trường"),
    ("✖ No key set yet", "✖ Chưa đặt key"),
    ("uma.moe rejected the API key.", "uma.moe từ chối API key."),
    (
        "uma.moe rate limit reached (429); try again later.",
        "uma.moe đã giới hạn tốc độ (429); hãy thử lại sau.",
    ),
    ("uma.moe API key verified.", "Đã xác minh uma.moe API key."),
    ("uma.moe API answered HTTP {}", "uma.moe API trả về HTTP {}"),
    ("uma.moe API returned invalid JSON: {}", "uma.moe API trả JSON không hợp lệ: {}"),
    ("uma.moe worker stopped.", "Worker uma.moe đã dừng."),
    (
        "Synced {} characters and {} affinity pairs.",
        "Đã đồng bộ {} nhân vật và {} cặp affinity.",
    ),
    ("uma.moe manifest answered HTTP {}", "manifest uma.moe trả về HTTP {}"),
    (
        "uma.moe manifest is not valid JSON: {}",
        "manifest uma.moe không phải JSON hợp lệ: {}",
    ),
    ("uma.moe answered HTTP {} for {}", "uma.moe trả HTTP {} cho {}"),
    ("gzip decode failed: {}", "giải nén gzip thất bại: {}"),
    ("resource JSON decode failed: {}", "giải mã JSON tài nguyên thất bại: {}"),
    // Inheritance advisor errors and notices.
    (
        "AI analysis unavailable; using the local baseline: {}",
        "Phân tích AI không khả dụng; dùng logic cơ bản cục bộ: {}",
    ),
    ("The AI returned no text.", "AI không trả về nội dung."),
    ("invalid Claude API JSON: {}", "JSON Claude API không hợp lệ: {}"),
    ("invalid Gemini API JSON: {}", "JSON Gemini API không hợp lệ: {}"),
    (
        "Gemini blocked the request ({}).",
        "Gemini đã chặn yêu cầu ({}).",
    ),
    (
        "Gemini blocked the answer ({}).",
        "Gemini đã chặn câu trả lời ({}).",
    ),
    (
        "Gemini ran out of output tokens (MAX_TOKENS) before finishing its answer.",
        "Gemini hết token đầu ra (MAX_TOKENS) trước khi hoàn tất câu trả lời.",
    ),
    (
        "Gemini returned no text (finish reason: {}).",
        "Gemini không trả về nội dung (lý do kết thúc: {}).",
    ),
    ("Ollama returned no message text.", "Ollama không trả về nội dung tin nhắn."),
    (
        "Ollama ran out of output tokens (num_predict {}) before finishing its answer.",
        "Ollama hết token đầu ra (num_predict {}) trước khi hoàn tất câu trả lời.",
    ),
    (
        "Ollama returned only reasoning and no answer text.",
        "Ollama chỉ trả về phần suy luận và không có nội dung trả lời.",
    ),
    (
        "couldn't prepare the AI request file: {}",
        "không chuẩn bị được tệp yêu cầu AI: {}",
    ),
    (
        "couldn't create the AI request folder: {}",
        "không tạo được thư mục yêu cầu AI: {}",
    ),
    (
        "couldn't secure the AI request folder: {}",
        "không bảo vệ được thư mục yêu cầu AI: {}",
    ),
    (
        "couldn't write the AI request file: {}",
        "không ghi được tệp yêu cầu AI: {}",
    ),
    ("Ollama returned invalid JSON: {}", "Ollama trả JSON không hợp lệ: {}"),
    (
        "The Ollama URL must use http or https.",
        "URL Ollama phải dùng http hoặc https.",
    ),
    (
        "couldn't run curl.exe for Ollama: {}",
        "không chạy được curl.exe cho Ollama: {}",
    ),
    ("Ollama isn't running on this server URL", "Ollama không chạy tại URL này"),
    ("OpenCode timed out.", "OpenCode quá thời gian."),
    ("OpenCode stopped.", "OpenCode đã dừng."),
    ("OpenCode returned no text.", "OpenCode không trả về nội dung."),
    (
        "OpenCode tried to call tools during a one-shot analysis and was stopped.",
        "OpenCode đã thử gọi công cụ trong phiên phân tích một bước nên đã bị dừng.",
    ),
    ("Analysis cancelled.", "Đã hủy phân tích."),
    (
        "OpenCode free-tier limit reached. Switch to another model or backend in Settings → AI assistant.",
        "OpenCode đã hết hạn mức miễn phí. Hãy đổi sang model hoặc backend khác trong Cài đặt → Trợ lý AI.",
    ),
    ("OpenCode error: {}", "Lỗi OpenCode: {}"),
    (
        "The AI reply did not contain a JSON object.",
        "Phản hồi AI không chứa đối tượng JSON.",
    ),
    (
        "The AI reply did not contain a complete JSON object.",
        "Phản hồi AI không chứa đối tượng JSON hoàn chỉnh.",
    ),
    ("The AI reply was not valid JSON: {}", "Phản hồi AI không phải JSON hợp lệ: {}"),
    (
        "The AI reply is missing the parents list.",
        "Phản hồi AI thiếu danh sách parents.",
    ),
    (
        "The AI reply has a parent without an id.",
        "Phản hồi AI có parent không kèm id.",
    ),
    (
        "The AI reply must name exactly two parents.",
        "Phản hồi AI phải nêu đúng hai parent.",
    ),
    ("The AI picked the trainee herself.", "AI đã chọn chính trainee."),
    ("The AI named unknown uma_id {}.", "AI đã nêu uma_id không tồn tại {}."),
    (
        "The AI picked the trainee's own character.",
        "AI đã chọn cùng nhân vật với trainee.",
    ),
    ("The AI named the same parent twice.", "AI đã nêu cùng một parent hai lần."),
    (
        "The AI picked two outfits of one character.",
        "AI đã chọn hai outfit của cùng một nhân vật.",
    ),
    ("Not enough eligible parents to build a pair.", "Không đủ parent hợp lệ để lập cặp."),
    ("Affinity {} ({})", "Độ hợp {} ({})"),
    ("Unique skill fits: {}", "Unique skill phù hợp: {}"),
    ("heuristic", "ước lượng"),
    ("Pink spark (aptitude): {} {}", "Spark hồng (aptitude): {} {}"),
    ("Blue spark (stat): {} +{}%", "Spark xanh dương (chỉ số): {} +{}%"),
    ("White spark (skill): {}", "Spark trắng (skill): {}"),
    (
        "◎ Excellent compatibility · ○ Good · △ Low | Blue = Stat · Pink = Aptitude · White = Skill",
        "◎ Tương hợp xuất sắc · ○ Tốt · △ Thấp | Blue = chỉ số · Pink = aptitude · White = skill",
    ),
    (
        "Top legacy picks for {} [{}] at {} {} {}: {} [{}] and {} [{}]. Pair compatibility {} ({}).",
        "Gợi ý legacy hàng đầu cho {} [{}] ở {} {} {}: {} [{}] và {} [{}]. Độ hợp cặp {} ({}).",
    ),
    (
        "Unavailable offline — sync from uma.moe or configure a local game folder",
        "Không có dữ liệu ngoại tuyến — đồng bộ uma.moe hoặc cấu hình thư mục game cục bộ",
    ),
    // Encyclopedia: borrowable Inheritance User IDs.
    ("ID: {}", "ID: {}"),
    ("📋 Copy ID", "📋 Sao chép ID"),
    ("✓ Copied", "✓ Đã sao chép"),
    (
        "Copy this trainer's User ID to follow her and borrow that parent",
        "Sao chép User ID của trainer này để follow cô ấy và mượn parent đó",
    ),
    ("More IDs (+{})", "Thêm ID (+{})"),
    ("{} · {} followers", "{} · {} người theo dõi"),
    ("{} white · {} wins", "{} white · {} thắng"),
    ("affinity {}", "độ hợp {}"),
    ("User ID from account/parents.md", "User ID từ account/parents.md"),
    (
        "No open-slot User ID returned by uma.moe",
        "uma.moe không trả về User ID nào còn chỗ trống",
    ),
    (
        "Add an uma.moe API key in Settings → Data to fetch borrowable User IDs",
        "Thêm uma.moe API key trong Cài đặt → Dữ liệu để lấy User ID có thể mượn",
    ),
    ("Copied User ID: {}", "Đã sao chép User ID: {}"),
    ("🌐 uma.moe", "🌐 uma.moe"),
    ("Copy CSV", "Sao chép CSV"),
    ("🎨 Drawing {}…", "🎨 Đang vẽ {}…"),
    ("Diagram", "Sơ đồ"),
    ("Chart", "Biểu đồ"),
    ("Visual grid", "Bảng trực quan"),
    ("No data", "Không có dữ liệu"),
    ("Total", "Tổng"),
    ("diagram", "sơ đồ"),
    ("chart", "biểu đồ"),
    ("grid", "bảng"),
    ("deck", "bộ thẻ"),
    (
        "Skipped deck block: unknown card id(s): {}",
        "Bỏ qua block bộ thẻ: id thẻ không tồn tại: {}",
    ),
    (
        "Skipped deck block: unknown uma id {}",
        "Bỏ qua block bộ thẻ: id uma không tồn tại {}",
    ),
    // Startup loading screen.
    ("Starting UmaYu…", "Đang khởi động UmaYu…"),
    ("Preparing…", "Đang chuẩn bị…"),
    ("Loading: {}", "Đang tải: {}"),
    ("Elapsed: {} ms", "Đã trôi qua: {} ms"),
    ("Last startup: {} ms", "Lần khởi động gần nhất: {} ms"),
    ("Your account and roster", "Tài khoản và danh sách sở hữu của bạn"),
    ("Knowledge base", "Cơ sở dữ liệu kiến thức"),
    ("Race simulator", "Trình mô phỏng đua"),
    ("AI assistant & security vault", "Trợ lý AI & kho bảo mật"),
    ("Digest, caches & schedule", "Digest, bộ nhớ đệm & lịch thi đấu"),
    ("Game audio & live services", "Âm thanh game & dịch vụ Live"),
    ("Preparing the home screen", "Chuẩn bị màn hình trang chủ"),
    (
        "UmaYu startup worker stopped unexpectedly.",
        "Tiến trình khởi động UmaYu đã dừng đột ngột.",
    ),
    // Graceful shutdown overlay.
    ("Shutting down UmaYu…", "Đang tắt UmaYu…"),
    ("Stopping: {}", "Đang dừng: {}"),
    ("Saving data and closing…", "Đang lưu dữ liệu và đóng…"),
    (
        "Saving settings and chat history",
        "Lưu cài đặt và lịch sử chat",
    ),
    ("Stopping the AI assistant", "Dừng trợ lý AI"),
    ("Cancelling UmaYuLive setup", "Hủy thiết lập UmaYuLive"),
    ("Closing Live 3D & Race 3D", "Đóng Live 3D & Race 3D"),
    ("Stopping game audio", "Dừng âm thanh game"),
    ("Force quit", "Buộc thoát"),
    // Full factory reset (Plan1 Phase 3).
    ("Factory reset", "Đặt lại ứng dụng về mặc định"),
    (
        "🗑 Reset app to factory defaults",
        "🗑 Đặt lại ứng dụng về mặc định",
    ),
    (
        "Permanently delete all user data, settings, caches, chat history, saved API keys and the auto-start entry, then return to first-launch setup. You'll be asked to confirm by typing RESET.",
        "Xóa vĩnh viễn toàn bộ dữ liệu người dùng, cài đặt, bộ nhớ đệm, lịch sử chat, API key đã lưu và mục tự khởi động, rồi quay về thiết lập lần chạy đầu. Bạn sẽ được yêu cầu xác nhận bằng cách nhập RESET.",
    ),
    (
        "⚠ Reset UmaYu to factory defaults?",
        "⚠ Đặt lại UmaYu về mặc định?",
    ),
    (
        "This permanently deletes all user data and settings and returns UmaYu to its first-launch state. This cannot be undone.",
        "Thao tác này sẽ xóa vĩnh viễn toàn bộ dữ liệu người dùng và cài đặt, đưa UmaYu về trạng thái lần chạy đầu. Không thể hoàn tác.",
    ),
    ("Will be permanently deleted:", "Sẽ bị xóa vĩnh viễn:"),
    (
        "Account roster, plans, results, insights and profile backups",
        "Danh sách sở hữu tài khoản, kế hoạch, kết quả, nhận định và bản sao lưu profile",
    ),
    (
        "App settings (theme, language, scale, layout), caches and one-time notices",
        "Cài đặt ứng dụng (giao diện, ngôn ngữ, tỷ lệ, bố cục), bộ nhớ đệm và các thông báo một lần",
    ),
    (
        "AI chat history, local chat logs, and agent/OpenCode data",
        "Lịch sử chat AI, nhật ký chat cục bộ và dữ liệu agent/OpenCode",
    ),
    (
        "Saved API keys in Windows Credential Manager",
        "API key đã lưu trong Windows Credential Manager",
    ),
    ("Windows auto-start entry", "Mục tự khởi động cùng Windows"),
    ("Will NOT be touched:", "Sẽ KHÔNG bị đụng tới:"),
    (
        "The UmaYu executable and app files",
        "Tệp chạy và tệp ứng dụng UmaYu",
    ),
    (
        "Bundled knowledge/data/ game data",
        "Dữ liệu game đi kèm trong knowledge/data/",
    ),
    (
        "Your Uma Musume game installations",
        "Các thư mục cài đặt game Uma Musume của bạn",
    ),
    (
        "Custom export folders outside UmaYu",
        "Các thư mục xuất tùy chỉnh nằm ngoài UmaYu",
    ),
    (
        "Type RESET to confirm (case-sensitive):",
        "Nhập RESET để xác nhận (phân biệt chữ hoa/thường):",
    ),
    (
        "⚠ Delete all data & reset",
        "⚠ Xóa toàn bộ dữ liệu & đặt lại",
    ),
    ("Resetting UmaYu…", "Đang đặt lại UmaYu…"),
    (
        "Stopping active services…",
        "Đang dừng các dịch vụ đang chạy…",
    ),
    (
        "Deleting user data, settings and caches…",
        "Đang xóa dữ liệu người dùng, cài đặt và bộ nhớ đệm…",
    ),
    ("Finishing reset…", "Đang hoàn tất đặt lại…"),
    (
        "Factory reset complete. UmaYu is back to its first-launch state.",
        "Đặt lại hoàn tất. UmaYu đã trở về trạng thái ban đầu.",
    ),
    (
        "Factory reset finished with {} issue(s). Some files may not have been removed.",
        "Đặt lại xong nhưng có {} vấn đề. Một số tệp có thể chưa bị xóa.",
    ),
    // Ask: conversation & message IDs and opt-in local chat logs.
    ("Copy message ID", "Sao chép ID tin nhắn"),
    ("ID", "ID"),
    ("Copy conversation ID", "Sao chép ID cuộc trò chuyện"),
    ("Conversation ID", "ID cuộc trò chuyện"),
    ("Copied conversation ID: {}", "Đã sao chép ID hội thoại: {}"),
    ("Copied message ID: {}", "Đã sao chép ID tin nhắn: {}"),
    ("Copied ID", "Đã sao chép ID"),
    ("⭐ Scenario", "⭐ Scenario"),
    ("⭐ Scenario core", "⭐ Thẻ lõi scenario"),
    ("⭐ Scenario core reserved", "⭐ Đã giữ chỗ thẻ lõi scenario"),
    (
        "⭐ Mandatory scenario core card",
        "⭐ Thẻ lõi bắt buộc của scenario",
    ),
    (
        "Includes mandatory {} core card: {}",
        "Đã có thẻ lõi bắt buộc của {}: {}",
    ),
    (
        "Missing mandatory {} core card ({})",
        "Thiếu thẻ lõi bắt buộc của {} ({})",
    ),
    (
        "AI set {} is missing a mandatory {} core card.",
        "Bộ AI {} thiếu thẻ lõi bắt buộc của {}.",
    ),
    (
        "📝 Local chat logs (for debugging & bug reports)",
        "📝 Nhật ký trò chuyện cục bộ (để gỡ lỗi & báo lỗi)",
    ),
    (
        "Enable local chat logging",
        "Bật ghi nhật ký trò chuyện cục bộ",
    ),
    (
        "Logs are stored only on this PC and never leave it unless you export or copy them yourself.",
        "Nhật ký chỉ được lưu trên máy tính này và không bao giờ rời khỏi máy trừ khi bạn tự xuất hoặc sao chép.",
    ),
    (
        "Logs are saved strictly on this PC in {}. They are never sent anywhere automatically. Each log keeps the conversation ID, message/reply IDs, chat text, and error details to help diagnose issues or attach to a bug report.",
        "Nhật ký được lưu hoàn toàn trên máy này tại {}. Chúng không bao giờ được tự động gửi đi đâu. Mỗi nhật ký lưu ID cuộc trò chuyện, ID tin nhắn/phản hồi, nội dung trò chuyện và chi tiết lỗi để giúp chẩn đoán hoặc đính kèm vào báo lỗi.",
    ),
    (
        "Local chat logging is off. No chat content is written to disk.",
        "Ghi nhật ký cục bộ đang tắt. Không có nội dung trò chuyện nào được ghi ra đĩa.",
    ),
    (
        "Maximum saved log files",
        "Số tệp nhật ký tối đa được lưu",
    ),
    ("{} log files · {} KB", "{} tệp nhật ký · {} KB"),
    ("📂 Open log folder", "📂 Mở thư mục nhật ký"),
    (
        "Open %APPDATA%\\UmaYu\\chat_logs\\ in File Explorer.",
        "Mở %APPDATA%\\UmaYu\\chat_logs\\ trong File Explorer.",
    ),
    (
        "📋 Copy active conversation diagnostic report",
        "📋 Sao chép báo cáo chẩn đoán cuộc trò chuyện hiện tại",
    ),
    (
        "A redacted copy of this conversation's log in JSON, ready to paste into a bug report.",
        "Bản sao đã che thông tin nhạy cảm của nhật ký cuộc trò chuyện này dạng JSON, sẵn sàng dán vào báo lỗi.",
    ),
    (
        "Copied the diagnostic report for this conversation.",
        "Đã sao chép báo cáo chẩn đoán của cuộc trò chuyện này.",
    ),
    (
        "No local chat log for this conversation yet.",
        "Chưa có nhật ký cục bộ cho cuộc trò chuyện này.",
    ),
    ("📤 Export bug report", "📤 Xuất báo cáo lỗi"),
    (
        "Save a local JSON copy of the current conversation log to a file you choose.",
        "Lưu bản sao JSON cục bộ của nhật ký cuộc trò chuyện hiện tại vào một tệp bạn chọn.",
    ),
    ("Export chat log", "Xuất nhật ký trò chuyện"),
    ("Exported chat log to {}", "Đã xuất nhật ký trò chuyện tới {}"),
    (
        "Could not export chat log: {}",
        "Không thể xuất nhật ký trò chuyện: {}",
    ),
    (
        "Delete every local chat log? This cannot be undone.",
        "Xóa mọi nhật ký trò chuyện cục bộ? Không thể hoàn tác.",
    ),
    (
        "Cleared {} local chat log file(s).",
        "Đã xóa {} tệp nhật ký trò chuyện cục bộ.",
    ),
    (
        "🗑 Clear all chat logs",
        "🗑 Xóa tất cả nhật ký trò chuyện",
    ),
    (
        "Delete all saved chat logs from %APPDATA%\\UmaYu\\chat_logs\\.",
        "Xóa tất cả nhật ký trò chuyện đã lưu khỏi %APPDATA%\\UmaYu\\chat_logs\\.",
    ),
    (
        "Open log folder failed: {}",
        "Mở thư mục nhật ký thất bại: {}",
    ),
    // Ask: local chat log security hardening.
    ("Bug report contents", "Nội dung báo cáo lỗi"),
    (
        "IDs & Errors only (Recommended for public issues)",
        "Chỉ ID & lỗi (Khuyến nghị cho báo lỗi công khai)",
    ),
    (
        "Full redacted transcript",
        "Toàn bộ bản trò chuyện đã che thông tin",
    ),
    (
        "Exports conversation and message IDs, timestamps, backend and model, tool names and error details, with all chat text removed.",
        "Xuất ID cuộc trò chuyện và tin nhắn, thời gian, backend và model, tên công cụ và chi tiết lỗi, đã bỏ toàn bộ nội dung trò chuyện.",
    ),
    (
        "Decrypts in memory and exports the transcript with secrets, local paths and trainer name redacted.",
        "Giải mã trong bộ nhớ và xuất bản trò chuyện với bí mật, đường dẫn cục bộ và tên huấn luyện viên đã được che.",
    ),
    (
        "🔒 DPAPI encrypted (this Windows user only)",
        "🔒 Mã hoá DPAPI (chỉ người dùng Windows này)",
    ),
    (
        "✓ HMAC-SHA256 tamper-checked",
        "✓ Kiểm tra toàn vẹn bằng HMAC-SHA256",
    ),
    (
        "🛡 Owner-only ACL · Secrets auto-scrubbed",
        "🛡 ACL chỉ chủ máy · Tự động che bí mật",
    ),
    (
        "Rotate the log integrity key? Every existing chat log will be deleted because old logs can no longer be verified.",
        "Tạo khoá toàn vẹn nhật ký mới? Mọi nhật ký hiện có sẽ bị xoá vì nhật ký cũ không còn xác minh được nữa.",
    ),
    ("⚠ Rotate & clear", "⚠ Tạo khoá mới & xoá"),
    (
        "Rotated the log integrity key and cleared {} old log file(s).",
        "Đã tạo khoá toàn vẹn nhật ký mới và xoá {} tệp nhật ký cũ.",
    ),
    ("Rotate key failed: {}", "Tạo khoá mới thất bại: {}"),
    (
        "🔄 Rotate log integrity key & clear old logs",
        "🔄 Tạo khoá toàn vẹn mới & xoá nhật ký cũ",
    ),
    (
        "Creates a new HMAC-SHA256 key in Windows Credential Manager and deletes the old logs, which can no longer be verified.",
        "Tạo khoá HMAC-SHA256 mới trong Windows Credential Manager và xoá nhật ký cũ vì không còn xác minh được.",
    ),
    // Deep deck advisor (Plan1 Phase 4).
    ("Deep Local Analysis", "Phân tích sâu cục bộ"),
    ("Auditing individual cards…", "Đang phân tích từng thẻ…"),
    ("Simulating skills…", "Đang mô phỏng skill…"),
    ("Optimizing 6-card synergy…", "Đang tối ưu synergy 6 thẻ…"),
    ("Final verification…", "Đang kiểm chứng cuối…"),
    ("AI deep review…", "AI đang rà soát sâu…"),
    ("Accel", "Accel"),
    ("Velocity", "Velocity"),
    ("Recovery", "Recovery"),
    ("Passive", "Nội tại"),
    ("Debuff", "Debuff"),
    ("Hint", "Hint"),
    ("Event", "Sự kiện"),
    ("Scenario link", "Link scenario"),
    ("Unique active", "Unique đang kích hoạt"),
    ("No key effect", "Không có hiệu ứng chính"),
    ("No fitting skills", "Không có skill phù hợp"),
    (
        "{} fitting skill(s) ({}) · {} off-fit",
        "{} skill phù hợp ({}) · {} skill không hợp",
    ),
    ("{} ({}/{})", "{} ({}/{})"),
    ("Meets the target stat curve", "Đạt đường chỉ số mục tiêu"),
    (
        "{} is {} below the target stat",
        "{} còn thấp hơn chỉ số mục tiêu {}",
    ),
    (
        "About {} stat points spill past the target (overflow)",
        "Khoảng {} điểm chỉ số vượt quá mục tiêu (tràn)",
    ),
    ("Skill pool covers {}", "Pool skill bao phủ {}"),
    (
        "No fitting Accel skill in the 6-card pool",
        "Không có skill Accel phù hợp trong pool 6 thẻ",
    ),
    (
        "No Recovery skill in the pool for a {} race",
        "Không có skill Recovery trong pool cho cự ly {}",
    ),
    ("Race Bonus totals {}%", "Tổng Race Bonus {}%"),
    (
        "{} scenario-linked card(s) match {}",
        "{} thẻ liên kết scenario khớp {}",
    ),
    (
        "Backed by the community meta sheet",
        "Có hậu thuẫn từ meta sheet cộng đồng",
    ),
    (
        "Stamina supports a full spurt (needs about {} Stamina)",
        "Stamina đủ cho full spurt (cần khoảng {} Stamina)",
    ),
    (
        "Stamina falls short of a full spurt (needs about {} Stamina)",
        "Stamina chưa đủ cho full spurt (cần khoảng {} Stamina)",
    ),
    ("Balanced 6-card set", "Bộ 6 thẻ cân bằng"),
    (
        "Verified 6-card deck: {} score · SP {} · {}% Race Bonus",
        "Deck 6 thẻ đã kiểm chứng: điểm {} · SP {} · Race Bonus {}%",
    ),
    (
        "Verified 6-card deck: {} score",
        "Deck 6 thẻ đã kiểm chứng: điểm {}",
    ),
    ("Whole-deck synergy verified", "Đã kiểm chứng synergy cả deck"),
    // Hybrid AI deck analysis (Plan1 Phase 5).
    ("AI Deep Analysis · {}", "Phân tích AI chuyên sâu · {}"),
    (
        "AI review is off; using the deep local analysis.",
        "Đã tắt rà soát AI; dùng phân tích sâu cục bộ.",
    ),
    (
        "No AI provider is configured; using the deep local analysis.",
        "Chưa cấu hình nhà cung cấp AI; dùng phân tích sâu cục bộ.",
    ),
    (
        "AI analysis unavailable; using the local deep analysis: {}",
        "Phân tích AI không khả dụng; dùng phân tích sâu cục bộ: {}",
    ),
    ("AI: {}", "AI: {}"),
    ("Set {}", "Bộ {}"),
    ("The AI named unknown card id {}.", "AI đã nêu mã thẻ không tồn tại {}."),
    (
        "The AI picked the trainee's own character card.",
        "AI đã chọn thẻ của chính nhân vật huấn luyện.",
    ),
    ("The AI repeated card id {}.", "AI đã lặp lại mã thẻ {}."),
    (
        "The AI reused the character {} across deck slots.",
        "AI đã dùng trùng nhân vật {} trong nhiều ô của deck.",
    ),
    (
        "The AI picked a non-SSR Friend Borrow card ({}).",
        "AI đã chọn thẻ Friend Borrow không phải SSR ({}).",
    ),
    (
        "The AI picked an unreleased Friend Borrow card ({}).",
        "AI đã chọn thẻ Friend Borrow chưa phát hành ({}).",
    ),
    (
        "The AI picked Friend Borrow card {} outside the candidate pool.",
        "AI đã chọn thẻ Friend Borrow {} ngoài danh sách ứng viên.",
    ),
    (
        "The AI picked unowned card id {}.",
        "AI đã chọn mã thẻ chưa sở hữu {}.",
    ),
    (
        "The AI picked card id {} outside the candidate pool.",
        "AI đã chọn mã thẻ {} ngoài danh sách ứng viên.",
    ),
    (
        "The AI reply is missing the sets list.",
        "Phản hồi AI thiếu danh sách sets.",
    ),
    (
        "The AI reply listed no deck sets.",
        "Phản hồi AI không liệt kê deck nào.",
    ),
    (
        "AI set {} is missing its cards list.",
        "Set AI {} thiếu danh sách thẻ.",
    ),
    (
        "AI set {} must list exactly 5 own cards.",
        "Set AI {} phải liệt kê đúng 5 thẻ sở hữu.",
    ),
    (
        "AI set {} has a card without a valid id.",
        "Set AI {} có thẻ không có mã hợp lệ.",
    ),
    (
        "AI set {} is missing a valid Friend Borrow id.",
        "Set AI {} thiếu mã Friend Borrow hợp lệ.",
    ),
    ("AI set {} breaks the deck rules.", "Set AI {} vi phạm quy tắc deck."),
    (
        "AI set {} scored {}, below the verified baseline floor {}.",
        "Set AI {} đạt {} điểm, dưới ngưỡng kiểm chứng {}.",
    ),
    (
        "The AI reply listed no usable deck sets.",
        "Phản hồi AI không có set deck khả dụng.",
    ),
    // Deep deck UI, Ask async tool and Planner deep deck advisor (Plan1 Phase 6).
    ("Missing \"uma\".", "Thiếu \"uma\"."),
    (
        "No card sets could be suggested for {}.",
        "Không thể gợi ý bộ thẻ nào cho {}.",
    ),
    (
        "The deck analysis stopped before it finished.",
        "Phân tích deck đã dừng trước khi hoàn tất.",
    ),
    (
        "The deck analysis stopped unexpectedly.",
        "Phân tích deck đã dừng bất ngờ.",
    ),
    (
        "The AI deck changed a locked slot; using the local deep analysis.",
        "Deck AI đã thay đổi ô bị khoá; dùng phân tích sâu cục bộ.",
    ),
    ("Card score: {}", "Điểm thẻ: {}"),
    ("Stats: {}", "Chỉ số: {}"),
    ("Skills: {}", "Skill: {}"),
    ("Deck", "Deck"),
    ("Card {}", "Thẻ {}"),
    (
        "Card-by-card stat & skill audit",
        "Kiểm tra chỉ số & skill từng thẻ",
    ),
    ("Deck score: {}", "Điểm deck: {}"),
    ("Deep analysis & 6-card synergy", "Phân tích sâu & synergy 6 thẻ"),
    ("Expected SP (simulation): {}", "SP dự kiến (mô phỏng): {}"),
    (
        "How many distinct 6-card sets to analyze (1 or 3)",
        "Số bộ 6 thẻ riêng cần phân tích (1 hoặc 3)",
    ),
    ("Key skills from the deck", "Skill chính từ deck"),
    ("LB{} Lv{}", "LB{} Lv{}"),
    (
        "Let the configured AI model review the finished analysis. Without a provider, or when the AI call fails, the deep local analysis is used instead.",
        "Để model AI đã cấu hình rà soát bản phân tích hoàn tất. Nếu chưa có nhà cung cấp hoặc gọi AI thất bại, phân tích sâu cục bộ sẽ được dùng thay thế.",
    ),
    ("MLB Lv{}", "MLB Lv{}"),
    (
        "No recommended deck matches these filters.",
        "Không có deck đề xuất nào khớp bộ lọc này.",
    ),
    (
        "Restart the deep analysis for this Umamusume and ignore the cached result.",
        "Chạy lại phân tích sâu cho Umamusume này và bỏ qua kết quả đã lưu cache.",
    ),
    ("Score {}", "Điểm {}"),
    ("Sets", "Số bộ"),
    ("Strengths", "Điểm mạnh"),
    ("Warnings", "Cảnh báo"),
    ("{} [{}]", "{} [{}]"),
    ("{} {}/{}", "{} {}/{}"),
    ("↻ Re-analyze", "↻ Phân tích lại"),
    ("⚙ AI settings", "⚙ Cài đặt AI"),
    ("⚠ {}", "⚠ {}"),
    ("✅ {}", "✅ {}"),
    ("✖ Cancel", "✖ Huỷ"),
    ("🤖 Use AI", "🤖 Dùng AI"),
    ("🤝 Friend · MLB Lv{}", "🤝 Mượn · MLB Lv{}"),
    ("Deep deck analysis", "Phân tích deck sâu"),
    ("🤖 AI", "🤖 AI"),
    (
        "Let the configured AI model review and refine the deep 6-card analysis; falls back to the local deep analysis when no provider is configured.",
        "Để model AI đã cấu hình rà soát và tinh chỉnh phân tích 6 thẻ chuyên sâu; tự quay về phân tích sâu cục bộ khi chưa có nhà cung cấp.",
    ),
    (
        "Pick a trainee before recommending a deck.",
        "Chọn một trainee trước khi gợi ý deck.",
    ),
    ("Deep deck recommendation", "Gợi ý deck sâu"),
    ("Deep analysis applied: {}", "Đã áp dụng phân tích sâu: {}"),
    (
        "The deck analysis found no legal 6-card deck for this plan.",
        "Phân tích deck không tìm được bộ 6 thẻ hợp lệ cho kế hoạch này.",
    ),
    ("Stat bonus", "Cộng chỉ số"),
    (
        "At least one source must stay enabled.",
        "Cần giữ ít nhất một nguồn dữ liệu đang bật.",
    ),
    (
        "Configure the local Global game folder in Settings → Game audio first.",
        "Hãy cấu hình thư mục game Global cục bộ trong Cài đặt → Âm thanh game trước.",
    ),
    (
        "Configure the local JP game folder in Settings → Game audio first.",
        "Hãy cấu hình thư mục game JP cục bộ trong Cài đặt → Âm thanh game trước.",
    ),
    (
        "Sync uma.moe data in Settings → Data and updates to use this source.",
        "Hãy đồng bộ dữ liệu uma.moe trong Cài đặt → Dữ liệu và cập nhật để dùng nguồn này.",
    ),
    (
        "uma.moe data not cached yet — sync in Settings → Data and updates → uma.moe API",
        "Chưa có dữ liệu uma.moe trong cache — hãy đồng bộ tại Cài đặt → Dữ liệu và cập nhật → uma.moe API",
    ),
    (
        "Local Global master.mdb: {} profiles",
        "master.mdb Local Global: {} hồ sơ",
    ),
    (
        "Local JP master.mdb: {} profiles",
        "master.mdb Local JP: {} hồ sơ",
    ),
    ("Reading {} profiles…", "Đang đọc hồ sơ {}…"),
    ("{}: not configured", "{}: chưa cấu hình"),
    ("Local Global master.mdb", "Local Global master.mdb"),
    ("Local JP master.mdb", "Local JP master.mdb"),
    (
        "Waiting for enabled sources to finish loading, or re-enable Global DB.",
        "Đang chờ các nguồn đã bật tải xong, hoặc hãy bật lại Global DB.",
    ),
    (
        "No Umamusume match the enabled sources yet. Sync uma.moe, configure a local game folder, or enable Global DB.",
        "Chưa có Umamusume nào khớp với các nguồn đã bật. Hãy đồng bộ uma.moe, cấu hình thư mục game cục bộ hoặc bật Global DB.",
    ),
    ("Suggested next", "Gợi ý tiếp theo"),
    (
        "Generating follow-up suggestions…",
        "Đang tạo gợi ý tiếp theo…",
    ),
    ("💡 Follow-up suggestions", "💡 Gợi ý câu hỏi tiếp theo"),
    (
        "After each completed reply, show 3 clickable follow-up prompts based on the last question and answer. Uses zero extra tokens when the model includes them inline; falls back cleanly to a short background request or local suggestions.",
        "Sau mỗi câu trả lời hoàn tất, hiển thị 3 gợi ý câu hỏi tiếp theo có thể bấm dựa trên câu hỏi và câu trả lời vừa rồi. Không tốn thêm token khi model trả kèm trực tiếp; nếu thiếu sẽ tự chuyển sang yêu cầu nền ngắn hoặc gợi ý cục bộ.",
    ),
    (
        "Show 3 follow-up suggestions after each reply",
        "Hiển thị 3 gợi ý câu hỏi tiếp theo sau mỗi câu trả lời",
    ),
    (
        "Run a quick simulation to compare builds for {}.",
        "Chạy mô phỏng nhanh để so sánh các build cho {}.",
    ),
    (
        "Suggest the best support card deck I own for {}.",
        "Gợi ý bộ support card tốt nhất tôi sở hữu cho {}.",
    ),
    (
        "Which skills and sparks should I prioritize for {}?",
        "Nên ưu tiên những skill và spark nào cho {}?",
    ),
    (
        "Compare {} with another strong card I own.",
        "So sánh {} với một support card mạnh khác tôi sở hữu.",
    ),
    (
        "Which Umamusume use {} best in the current scenario?",
        "Những Umamusume nào dùng {} tốt nhất ở scenario hiện tại?",
    ),
    (
        "Check {}'s key effects at my owned LB and level.",
        "Kiểm tra hiệu ứng chính của {} ở LB và level tôi đang sở hữu.",
    ),
    (
        "Show the best style ranking and decks for {}.",
        "Xem xếp hạng style và deck tốt nhất cho {}.",
    ),
    (
        "Check the stamina requirement and key accel skills for {}.",
        "Kiểm tra yêu cầu Stamina và các skill tăng tốc chính cho {}.",
    ),
    (
        "Which of my owned umas fits {} best?",
        "Uma nào tôi sở hữu hợp với {} nhất?",
    ),
    (
        "Verify these recommendations with a race simulation.",
        "Kiểm chứng các gợi ý này bằng mô phỏng đua.",
    ),
    (
        "Compare these decks with my owned LB/level effects.",
        "So sánh các deck này theo hiệu ứng ở LB/level tôi đang có.",
    ),
    (
        "List the highest-value skills and SP priorities for this build.",
        "Liệt kê các skill giá trị cao nhất và thứ tự ưu tiên SP cho build này.",
    ),
    (
        "Check stamina safety and possible skill swaps.",
        "Kiểm tra độ an toàn Stamina và các skill có thể thay thế.",
    ),
    (
        "Turn this recommendation into a saved career plan draft.",
        "Chuyển gợi ý này thành bản nháp kế hoạch career.",
    ),
    (
        "Compare the top 2 alternatives and explain the trade-offs.",
        "So sánh 2 phương án tốt nhất và giải thích sự đánh đổi.",
    ),
    (
        "Check what would improve this build most next.",
        "Kiểm tra yếu tố nào sẽ cải thiện build này nhiều nhất tiếp theo.",
    ),
    (
        "Which owned cards or umas should I prioritize next?",
        "Tôi nên ưu tiên nâng cấp card hoặc uma nào tiếp theo?",
    ),
    // Phase 4: Unified Thinking & Reasoning Engine.
    ("Enhanced", "Tăng cường"),
    ("Low", "Thấp"),
    ("Deep", "Sâu"),
    ("Native thinking · {}", "Suy luận gốc · {}"),
    (
        "Native thinking + structured checklist · {}",
        "Suy luận gốc + checklist có cấu trúc · {}",
    ),
    ("Structured reasoning · {}", "Suy luận có cấu trúc · {}"),
    (
        "Simulated thinking (non-thinking model) · {}",
        "Suy luận mô phỏng (model không có thinking) · {}",
    ),
    ("Thinking off", "Đã tắt suy luận"),
    (
        "🧠 Thinking: native reasoning tokens supported",
        "🧠 Thinking: hỗ trợ reasoning token gốc",
    ),
    ("🧠 Thinking & Reasoning", "🧠 Thinking & Reasoning"),
    (
        "Gives non-thinking models structured simulated thinking (<think>…</think>) and lets thinking models optionally layer UmaYu's verification checklist for higher accuracy. Also adds leading \"reasoning\" deliberation to Deck and Inheritance AI advisors.",
        "Trang bị suy luận mô phỏng có cấu trúc (<think>…</think>) cho các model không có thinking, và cho phép model có thinking tùy chọn chồng thêm checklist kiểm chứng của UmaYu để tăng độ chính xác. Đồng thời bổ sung bước phân tích \"reasoning\" ở đầu JSON cho cố vấn Deck và Kế thừa bằng AI.",
    ),
    (
        "Use native thinking when supported, or simulated thinking automatically when not",
        "Dùng thinking gốc khi model hỗ trợ, hoặc tự động dùng suy luận mô phỏng khi không có",
    ),
    (
        "Always layer UmaYu's structured verification checklist (all models)",
        "Luôn áp dụng checklist kiểm chứng có cấu trúc của UmaYu (mọi model)",
    ),
    (
        "Disable thinking directives and advisor reasoning config",
        "Tắt chỉ dẫn suy luận và cấu hình reasoning cho advisor",
    ),
    (
        "Concise 3-bullet check and smaller reasoning budget",
        "Kiểm tra ngắn gọn 3 gạch đầu dòng và ngân sách reasoning nhỏ",
    ),
    (
        "Balanced 4-step Uma Musume verification",
        "Kiểm chứng cân bằng 4 bước theo luật Uma Musume",
    ),
    (
        "Thorough analysis with explicit legality self-critique",
        "Phân tích kỹ lưỡng kèm bước tự phản biện kiểm tra tính hợp lệ",
    ),
    (
        "Show collapsible thought process in Ask chat",
        "Hiển thị khối quá trình suy nghĩ thu gọn được trong Ask",
    ),
    (
        "Use structured reasoning in Deck & Inheritance AI advisors",
        "Dùng suy luận có cấu trúc cho cố vấn Deck và Kế thừa bằng AI",
    ),
    ("Reasoning (Simulated)…", "Đang suy luận (Mô phỏng)…"),
    ("Thinking…", "Đang suy nghĩ…"),
    ("Thought process · Simulated", "Quá trình suy nghĩ · Mô phỏng"),
    ("Thought process", "Quá trình suy nghĩ"),
    ("Collapse thought process", "Thu gọn quá trình suy nghĩ"),
    ("Expand thought process", "Mở rộng quá trình suy nghĩ"),
    ("Deliberating…", "Đang cân nhắc…"),
    // Phase 2 (Plan1): Manual Thinking Toggle & Always-On lock.
    (
        "Built-in thinking (always on) · {}",
        "Thinking tích hợp sẵn (luôn bật) · {}",
    ),
    (
        "Built-in thinking (always on) + checklist · {}",
        "Thinking tích hợp sẵn (luôn bật) + checklist · {}",
    ),
    (
        "Enable Thinking & Reasoning",
        "Bật Thinking & Reasoning",
    ),
    (
        "🔒 Always on automatically for this model",
        "🔒 Luôn bật tự động cho model này",
    ),
    (
        "Built-in thinking is always enabled automatically on this model and cannot be turned off.",
        "Thinking tích hợp sẵn luôn tự động bật trên model này và không thể tắt.",
    ),
    (
        "Built-in thinking is always enabled automatically on this model. Click to open Settings.",
        "Thinking tích hợp sẵn luôn tự động bật trên model này. Nhấp để mở Cài đặt.",
    ),
    (
        "Click to toggle ON/OFF · Right-click for Settings",
        "Nhấp để bật/tắt · Chuột phải để mở Cài đặt",
    ),
    ("Thinking enabled", "Đã bật thinking"),
    ("Thinking disabled", "Đã tắt thinking"),
    (
        "Thinking enabled for next turns (full prompt refreshes on a new chat).",
        "Đã bật thinking cho các lượt tiếp theo (prompt đầy đủ làm mới ở chat mới).",
    ),
    (
        "Thinking disabled for next turns (full prompt refreshes on a new chat).",
        "Đã tắt thinking cho các lượt tiếp theo (prompt đầy đủ làm mới ở chat mới).",
    ),
    // Phase 3 (Plan1): API key paste normalization, Show/Hide and inline save feedback.
    ("Show key", "Hiện key"),
    ("Hide key", "Ẩn key"),
    (
        "Paste your API key above first",
        "Hãy dán API key vào ô phía trên trước",
    ),
    ("The key is empty.", "Key đang trống."),
    (
        "The key has spaces around it.",
        "Key có khoảng trắng ở đầu hoặc cuối.",
    ),
    (
        "The key contains a control character.",
        "Key chứa ký tự điều khiển không hợp lệ.",
    ),
    (
        "The key contains characters that are not ASCII.",
        "Key chứa ký tự không phải ASCII.",
    ),
    ("The key contains a space.", "Key chứa khoảng trắng."),
    (
        "An Anthropic key starts with sk-ant-.",
        "Key Anthropic phải bắt đầu bằng sk-ant-.",
    ),
    (
        "A Google AI key starts with AIza.",
        "Key Google AI phải bắt đầu bằng AIza.",
    ),
    (
        "The key is too short to be real.",
        "Key quá ngắn nên không hợp lệ.",
    ),
    (
        "The key is too long to be real.",
        "Key quá dài nên không hợp lệ.",
    ),
    // Phase 4 (Plan1): Hybrid Local + Online Web Search (native + opt-in SerpAPI).
    ("Search ON", "Tìm web BẬT"),
    ("Search OFF", "Tìm web TẮT"),
    ("SerpAPI ON", "SerpAPI BẬT"),
    ("Key needed", "Cần key"),
    ("Sources", "Nguồn"),
    ("Searching the web…", "Đang tìm trên web…"),
    ("Searched the web", "Đã tìm trên web"),
    ("Web search enabled", "Đã bật tìm kiếm web"),
    ("Web search disabled", "Đã tắt tìm kiếm web"),
    ("SerpAPI web search enabled", "Đã bật tìm kiếm web SerpAPI"),
    ("SerpAPI web search disabled", "Đã tắt tìm kiếm web SerpAPI"),
    (
        "Save a SerpAPI key in Settings → AI assistant to enable web search for this model.",
        "Hãy lưu key SerpAPI trong Cài đặt → Trợ lý AI để bật tìm kiếm web cho model này.",
    ),
    (
        "Hybrid Local + Native Web Search is ON. Click to turn OFF · Right-click for Settings.",
        "Tìm kiếm kết hợp (Cục bộ + Web gốc) đang BẬT. Bấm để TẮT · Chuột phải để mở Cài đặt.",
    ),
    (
        "Web Search is OFF (using local game data only). Click to turn ON · Right-click for Settings.",
        "Tìm kiếm Web đang TẮT (chỉ dùng dữ liệu cục bộ). Bấm để BẬT · Chuột phải để mở Cài đặt.",
    ),
    (
        "Hybrid Local + SerpAPI Web Search is ON (max 4 queries/question). Click to turn OFF · Right-click for Settings.",
        "Tìm kiếm kết hợp (Cục bộ + SerpAPI) đang BẬT (tối đa 4 truy vấn/câu hỏi). Bấm để TẮT · Chuột phải để mở Cài đặt.",
    ),
    (
        "This model has no native web search. Add a SerpAPI key in Settings → AI assistant to enable online search.",
        "Model này không có tìm kiếm web gốc. Thêm key SerpAPI trong Cài đặt → Trợ lý AI để bật tìm kiếm trực tuyến.",
    ),
    (
        "This model has no native web search (default OFF). Click to toggle SerpAPI search (requires SerpAPI key) · Right-click for Settings.",
        "Model này không có tìm kiếm web gốc (mặc định TẮT). Bấm để bật/tắt SerpAPI (cần key SerpAPI) · Chuột phải để mở Cài đặt.",
    ),
    ("🌐 Web Search", "🌐 Tìm kiếm Web"),
    (
        "Combine UmaYu's local game data with live web search for recent banners, new scenarios, and meta shifts. Local game data always takes priority; web-sourced facts are labeled as online search.",
        "Kết hợp dữ liệu game cục bộ của UmaYu với tìm kiếm web trực tiếp cho banner mới, scenario mới và thay đổi meta. Dữ liệu cục bộ luôn được ưu tiên; thông tin từ web được gắn nhãn tìm kiếm trực tuyến.",
    ),
    (
        "Enable native web search on supported models (Gemini, Claude) — default ON",
        "Bật tìm kiếm web gốc trên model hỗ trợ (Gemini, Claude) — mặc định BẬT",
    ),
    (
        "Enable third-party SerpAPI search on non-native models (Ollama, OpenCode) — default OFF",
        "Bật tìm kiếm SerpAPI bên thứ ba trên model không hỗ trợ gốc (Ollama, OpenCode) — mặc định TẮT",
    ),
    (
        "Use online search in Deck & Inheritance AI advisors",
        "Dùng tìm kiếm trực tuyến trong cố vấn AI Deck & Inheritance",
    ),
    (
        "Privacy notice: Ollama stays local, but SerpAPI search queries leave your PC to serpapi.com (personal paths, trainer name, and secrets are scrubbed).",
        "Lưu ý quyền riêng tư: Ollama vẫn chạy cục bộ, nhưng truy vấn tìm kiếm SerpAPI sẽ gửi tới serpapi.com (đường dẫn cục bộ, tên trainer và bí mật đều được xóa lọc).",
    ),
    (
        "SerpAPI key stored in Windows Credential Vault (DPAPI)",
        "Key SerpAPI đã lưu trong Windows Credential Vault (DPAPI)",
    ),
    (
        "SerpAPI key loaded from SERPAPI_API_KEY",
        "Key SerpAPI được nạp từ biến môi trường SERPAPI_API_KEY",
    ),
    (
        "No SerpAPI key configured — third-party search will stay inactive",
        "Chưa có key SerpAPI — tìm kiếm bên thứ ba sẽ tạm tắt",
    ),
    (
        "Optional: add a SerpAPI key for Ollama / OpenCode web search",
        "Tùy chọn: thêm key SerpAPI để tìm kiếm web cho Ollama / OpenCode",
    ),
    (
        "Paste your SerpAPI key from serpapi.com",
        "Dán key SerpAPI từ serpapi.com",
    ),
    ("🔌 Verify key", "🔌 Kiểm tra key"),
    (
        "Checks GET /account.json on serpapi.com without consuming search credits.",
        "Kiểm tra GET /account.json trên serpapi.com mà không tốn lượt tìm kiếm.",
    ),
    ("Get key at serpapi.com", "Lấy key tại serpapi.com"),
    (
        "The key has characters a key cannot contain.",
        "Key chứa ký tự không hợp lệ.",
    ),
    (
        "✔ Verified · {} · {} · {} searches left",
        "✔ Đã xác minh · {} · {} · còn {} lượt tìm",
    ),
    (
        "✔ Verified · {} · {}",
        "✔ Đã xác minh · {} · {}",
    ),
    (
        "✨ Refine recommended decks with AI",
        "✨ Tinh chỉnh deck đề xuất bằng AI",
    ),
    ("AI off", "AI tắt"),
    ("⤢ Expand", "⤢ Mở rộng"),
    ("⤡ Compact", "⤡ Thu gọn"),
    ("Expand the AI chat box", "Mở rộng khung trò chuyện AI"),
    ("Make the AI chat box compact", "Thu gọn khung trò chuyện AI"),
    ("✔ Copied", "✔ Đã sao chép"),
    (
        "Enter to send · Shift+Enter for new line",
        "Enter để gửi · Shift+Enter để xuống dòng",
    ),
    ("↺ Reset to original", "↺ Khôi phục bản gốc"),
    ("More Stamina", "Thêm Stamina"),
    ("More Speed / Wit", "Thêm Speed / Wit"),
    ("Focus Gold Recovery", "Ưu tiên Gold Recovery"),
    ("Owned cards only", "Chỉ thẻ đang sở hữu"),
    ("Swap Friend Borrow", "Đổi thẻ Friend Borrow"),
    (
        "Apply this adjustment prompt to the current decks",
        "Áp dụng gợi ý tinh chỉnh này cho các bộ deck hiện tại",
    ),
    ("You", "Bạn"),
    ("AI", "AI"),
    ("Send", "Gửi"),
    (
        "Tell AI what to adjust (e.g., 'I have Kitasan 1LB, borrow Kitasan MLB, add Stamina for 3200m')…",
        "Cho AI biết cần chỉnh gì (vd: 'Mình có Kitasan 1LB, mượn Kitasan MLB, thêm Stamina cho 3200m')…",
    ),
    (
        "Refining decks and re-simulating…",
        "Đang tinh chỉnh deck và mô phỏng lại…",
    ),
    (
        "Refined decks updated and re-simulated.",
        "Đã cập nhật và mô phỏng lại các bộ deck sau tinh chỉnh.",
    ),
    (
        "Undid the last deck refinement.",
        "Đã hoàn tác lần tinh chỉnh deck gần nhất.",
    ),
    (
        "Restored the original recommended decks.",
        "Đã khôi phục các bộ deck đề xuất ban đầu.",
    ),
    (
        "Updated the recommended decks based on your request.",
        "Đã cập nhật các bộ deck đề xuất theo yêu cầu của bạn.",
    ),
    (
        "Enter a refinement request before sending.",
        "Hãy nhập yêu cầu tinh chỉnh trước khi gửi.",
    ),
    ("Refinement cancelled.", "Đã hủy tinh chỉnh."),
    (
        "Enable '🤖 Use AI' to refine recommended decks with AI.",
        "Hãy bật '🤖 Use AI' để tinh chỉnh deck đề xuất bằng AI.",
    ),
    (
        "No AI provider is configured in Settings → AI assistant.",
        "Chưa cấu hình AI provider trong Settings → AI assistant.",
    ),
    (
        "Kept your requested card override(s) — check the ⚠ warning(s) below.",
        "Đã giữ các thẻ bạn yêu cầu ghi đè — kiểm tra cảnh báo ⚠ bên dưới.",
    ),
    (
        "⚠ Missing mandatory {} core card (kept per your request).",
        "⚠ Thiếu thẻ lõi bắt buộc của {} (vẫn giữ theo yêu cầu của bạn).",
    ),
    (
        "⚠ Uses unowned card(s) despite Owned-only filter: {} (kept per your request).",
        "⚠ Có thẻ chưa sở hữu dù đang bật chỉ thẻ sở hữu: {} (vẫn giữ theo yêu cầu của bạn).",
    ),
    (
        "Refined set {} is missing its cards list.",
        "Bộ tinh chỉnh {} bị thiếu danh sách thẻ.",
    ),
    (
        "Refined set {} must list exactly 5 own cards.",
        "Bộ tinh chỉnh {} phải liệt kê đúng 5 thẻ sở hữu.",
    ),
    (
        "Refined set {} has a card without a valid id.",
        "Bộ tinh chỉnh {} có thẻ không có id hợp lệ.",
    ),
    (
        "Refined set {} is missing a valid Friend Borrow id.",
        "Bộ tinh chỉnh {} bị thiếu id Friend Borrow hợp lệ.",
    ),
    (
        "Refined set {} breaks the deck rules.",
        "Bộ tinh chỉnh {} vi phạm quy tắc deck.",
    ),
    ("Refined Set {}", "Bộ tinh chỉnh {}"),
    // Phase 1: Hardened Encrypted Vault & Process Hardening.
    (
        "🔐 Stored in encrypted vault.dat (DPAPI)",
        "🔐 Đã lưu trong vault.dat được mã hóa (DPAPI)",
    ),
    (
        "🔐 Moved to encrypted vault.dat (DPAPI)",
        "🔐 Đã chuyển sang vault.dat được mã hóa (DPAPI)",
    ),
    (
        "Key saved to encrypted vault.dat (DPAPI).",
        "Đã lưu khóa vào vault.dat được mã hóa (DPAPI).",
    ),
    (
        "Saved the uma.moe API key in encrypted vault.dat.",
        "Đã lưu khóa API uma.moe vào vault.dat được mã hóa.",
    ),
    (
        "Encrypt the key with DPAPI and store it in vault.dat",
        "Mã hóa khóa bằng DPAPI và lưu vào vault.dat",
    ),
    (
        "Remove the uma.moe API key from vault.dat",
        "Xóa khóa API uma.moe khỏi vault.dat",
    ),
    (
        "Hide key (auto-hides after 15 s)",
        "Ẩn khóa (tự ẩn sau 15 giây)",
    ),
    (
        "Show key (auto-hides after 15 s)",
        "Hiện khóa (tự ẩn sau 15 giây)",
    ),
    (
        "🔐 Encrypted Vault & Master Passphrase",
        "🔐 Kho mã hóa & Mật khẩu khóa chính",
    ),
    ("DPAPI + Domain Entropy", "DPAPI + Entropy động"),
    (
        "Master Passphrase · AES-256-GCM",
        "Mật khẩu khóa chính · AES-256-GCM",
    ),
    ("🔒 Locked", "🔒 Đang khóa"),
    ("🔓 Unlocked", "🔓 Đã mở khóa"),
    ("RAM sealed + VirtualLock", "RAM niêm phong + VirtualLock"),
    ("RAM sealed", "RAM niêm phong"),
    ("RAM sealing unavailable", "Không thể niêm phong RAM"),
    (
        "Process hardening {}/{}",
        "Gia cố tiến trình {}/{}",
    ),
    (
        "🔒 Vault is locked — unlock it to use saved API keys.",
        "🔒 Kho bảo mật đang khóa — hãy mở khóa để dùng API key đã lưu.",
    ),
    ("🔒 Unlock vault", "🔒 Mở khóa kho"),
    ("🔒 Lock vault now", "🔒 Khóa kho ngay"),
    (
        "Vault unlocked. Saved API keys are ready.",
        "Đã mở khóa kho. Các API key đã lưu sẵn sàng sử dụng.",
    ),
    (
        "Vault locked and RAM keys wiped.",
        "Đã khóa kho và xóa khóa trong RAM.",
    ),
    (
        "Master passphrase saved (AES-256-GCM).",
        "Đã lưu mật khẩu khóa chính (AES-256-GCM).",
    ),
    (
        "Master passphrase removed. Vault now uses DPAPI + domain entropy.",
        "Đã gỡ mật khẩu khóa chính. Kho hiện dùng DPAPI + entropy động.",
    ),
    (
        "Enter your master passphrase to unlock saved API keys.",
        "Nhập mật khẩu khóa chính để mở khóa các API key đã lưu.",
    ),
    ("Master passphrase", "Mật khẩu khóa chính"),
    ("Current passphrase", "Mật khẩu hiện tại"),
    ("New passphrase (min 8 chars)", "Mật khẩu mới (tối thiểu 8 ký tự)"),
    ("Confirm new passphrase", "Xác nhận mật khẩu mới"),
    ("Set master passphrase", "Đặt mật khẩu khóa chính"),
    ("Change master passphrase", "Đổi mật khẩu khóa chính"),
    ("Remove master passphrase", "Gỡ mật khẩu khóa chính"),
    (
        "Change or remove your master passphrase (requires your current passphrase):",
        "Đổi hoặc gỡ mật khẩu khóa chính (cần nhập mật khẩu hiện tại):",
    ),
    (
        "Optional: add a master passphrase (PBKDF2-HMAC-SHA256 210k + AES-256-GCM) on top of DPAPI so other processes under your Windows account cannot read saved keys.",
        "Tùy chọn: thêm mật khẩu khóa chính (PBKDF2-HMAC-SHA256 210k + AES-256-GCM) chồng lên DPAPI để tiến trình khác dưới cùng tài khoản Windows không thể đọc khóa đã lưu.",
    ),
    ("Deriving vault key…", "Đang dẫn xuất khóa bảo mật…"),
    // Phase 3: Global Developer mode & Race 3D gating.
    (
        "Advanced (Developer mode)",
        "Tùy chọn nâng cao (Chế độ nhà phát triển)",
    ),
    ("Developer mode", "Chế độ nhà phát triển"),
    ("Developer", "Nhà phát triển"),
    (
        "Enable to reveal experimental developer features such as 3D Race Simulation (UmaYuLive) in Race sim.",
        "Bật để hiển thị các tính năng thử nghiệm dành cho nhà phát triển như Mô phỏng đua 3D (UmaYuLive) trong Race sim.",
    ),
    ("Developer mode enabled.", "Đã bật chế độ nhà phát triển."),
    ("Developer mode turned off.", "Đã tắt chế độ nhà phát triển."),
    (
        "Developer mode turned off and Race 3D stopped.",
        "Đã tắt chế độ nhà phát triển và dừng Race 3D.",
    ),
    ("🏁 Race 3D", "🏁 Race 3D"),
    // Phase 4: Command Code Provider API support.
    (
        "⚡ Command Code API · your key",
        "⚡ Command Code API · key của bạn",
    ),
    (
        "Access curated Claude, GPT, Gemini, and open models via Command Code Provider API with your key.",
        "Dùng các model Claude, GPT, Gemini và mã nguồn mở qua Command Code Provider API bằng key của bạn.",
    ),
    (
        "Command Code rejected the request because CommandCode-Session-Id was missing or invalid (session_id_required). Start a new conversation or retry.",
        "Command Code từ chối yêu cầu vì thiếu hoặc sai header CommandCode-Session-Id (session_id_required). Hãy tạo cuộc trò chuyện mới hoặc thử lại.",
    ),
    (
        "Command Code API error ({}): {}",
        "Lỗi Command Code API ({}): {}",
    ),
    ("Command Code API error: {}", "Lỗi Command Code API: {}"),
    (
        "Not a usable Command Code model id: {}",
        "ID model Command Code không hợp lệ: {}",
    ),
    (
        "invalid Command Code API JSON: {}",
        "JSON trả về từ Command Code API không hợp lệ: {}",
    ),
    (
        "No Command Code API key. Enter one in ⚙ Settings → AI assistant or set COMMAND_CODE_API_KEY.",
        "Chưa có Command Code API key. Hãy nhập trong ⚙ Cài đặt → Trợ lý AI hoặc đặt biến môi trường COMMAND_CODE_API_KEY.",
    ),
    (
        "Save your key and click Verify key & Refresh models to load the live Command Code model list, or enter a model ID below.",
        "Lưu key và nhấn Kiểm tra key & Làm mới model để tải danh sách model Command Code mới nhất, hoặc nhập ID model thủ công bên dưới.",
    ),
    ("Custom model ID:", "ID model tùy chỉnh:"),
    (
        "🛡 Automatically sends CommandCode-Session-Id per conversation",
        "🛡 Tự động gửi CommandCode-Session-Id riêng cho mỗi cuộc trò chuyện",
    ),
    (
        "🔌 Verify key & Refresh models",
        "🔌 Kiểm tra key & Làm mới model",
    ),
    (
        "Calls GET /provider/v1/models on api.commandcode.ai to verify TLS and load live models without spending chat tokens.",
        "Gọi GET /provider/v1/models trên api.commandcode.ai để kiểm tra TLS và tải danh sách model mà không tốn token chat.",
    ),
    (
        "Requests connect only to api.commandcode.ai/provider/v1 over TLS 1.3/1.2. You can also supply COMMAND_CODE_API_KEY via environment variable. Docs:",
        "Yêu cầu chỉ kết nối tới api.commandcode.ai/provider/v1 qua TLS 1.3/1.2. Bạn cũng có thể cấp key bằng biến môi trường COMMAND_CODE_API_KEY. Tài liệu:",
    ),
    ("{} tokens", "{} token"),
    (
        "Connects straight to api.anthropic.com, generativelanguage.googleapis.com or api.commandcode.ai instead of through the system proxy. Turn it on when you do not trust what sits between this PC and the internet.",
        "Kết nối thẳng tới api.anthropic.com, generativelanguage.googleapis.com hoặc api.commandcode.ai thay vì qua proxy hệ thống. Bật khi bạn không tin tưởng lớp trung gian giữa máy tính và internet.",
    ),
];
