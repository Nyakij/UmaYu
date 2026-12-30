# Hướng dẫn Build và Cài đặt Unity Live (UmaYuLive)

Tài liệu này hướng dẫn cách chuẩn bị môi trường, dùng bộ add-on [`Nyakij/UmaYuLive`](https://github.com/Nyakij/UmaYuLive) để tải đúng `UmaViewer` commit `07f82e9f` và áp 64 bản vá, build và liên kết bản fork Unity (`UmaYuLive`) với ứng dụng UmaYu.

---

## 1. Kiến trúc & Bản quyền

- **Mục đích:** `UmaYuLive` là bản fork cục bộ từ dự án mã nguồn mở [UmaViewer](https://github.com/katboi01/UmaViewer) của tác giả katboi01, được bổ sung tầng máy chủ IPC (giao thức JSON qua TCP loopback) và các bộ điều khiển tự động hóa (bootstrap, camera, hiệu ứng sân khấu, chụp ảnh supersampling).
- **Vị trí tệp:** Nằm **hoàn toàn ngoài kho mã nguồn GPL-3.0 của UmaYu** (mặc định tại `%LOCALAPPDATA%\UmaYu\umayulive\` hoặc thư mục riêng ngoài kho mã nguồn).
- **Bản quyền:** UmaViewer không kèm tệp LICENSE chính thức (thuộc diện *All rights reserved* theo quy định GitHub). Do đó, mã nguồn Unity fork chỉ phục vụ nhu cầu cá nhân của người dùng, không gộp hay phân phối lại trong kho mã nguồn chính của UmaYu.

### 1.1 Phạm vi độ trung thực: chỉ JP (JP-only)

- **Mục tiêu độ trung thực** (chất lượng hình ảnh, ánh sáng, camera, hiệu ứng sân khấu) và việc nghiệm thu Live 3D chỉ được đo trên **dữ liệu game JP** (`<Thư_mục_game_JP>`, `Region = Jp`) và **pipeline URP của bản JP**. Đây là mốc tham chiếu duy nhất cho Live 3D.
- **Playback Live trên Global** vẫn hoạt động như hiện tại (đọc catalog, âm thanh và asset bình thường), nhưng **không** nằm trong mục tiêu nghiệm thu độ trung thực. Mọi công việc riêng cho Global — cân bằng phơi sáng/màu, bloom diffusion, tối ưu URP hay parity hình ảnh Global — đều **ngoài phạm vi** của kế hoạch hiện tại.
- **Không loại bỏ** các phần hỗ trợ Global đã có (nhận diện thư mục cài đặt Global, đọc audio/asset, catalog bài hát); chỉ không mở rộng thêm tối ưu dành riêng cho Global.

---

## 2. Yêu cầu Môi trường

1. **Hệ điều hành:** Windows 10 hoặc Windows 11 (64-bit).
2. **Unity Editor:** Phiên bản `2022.3.62f1` hoặc `2022.3.62f3` (cài đặt thông qua [Unity Hub](https://unity.com/download)).
3. **Mô-đun Unity Build:**
   - `Windows Build Support (IL2CPP)`
   - `Windows Build Support (Mono)`
4. **Visual Studio:** Visual Studio 2022 (Community hoặc BuildTools) kèm thành phần:
   - *Desktop development with C++* (MSVC v143 trở lên, Windows 10/11 SDK) phục vụ biên dịch IL2CPP.
5. **Dữ liệu trò chơi:** Bản cài đặt game Umamusume: Pretty Derby (Global hoặc JP) đã tải đầy đủ dữ liệu thông qua tính năng *Download All* trong game.

---

## 3. Bộ add-on & bản vá (`Nyakij/UmaYuLive`)

Bản fork không còn phải dọn tay: bộ add-on [`Nyakij/UmaYuLive`](https://github.com/Nyakij/UmaYuLive) chứa
`addon/` (166 tệp), `patches/manifest.json`, `patches/delete_files.json`, 64 bản vá
`patches/files/*.upatch.json` và hai tệp cài đặt `setup-umayu-live.ps1` / `Setup-UmaYuLive.bat`.

- **Chỉ tương thích `katboi01/UmaViewer` commit [`07f82e9f`](https://github.com/katboi01/UmaViewer/commit/07f82e9fa08f23c1cda3a9be3045a09372eae8bb) (2026-07-18).** Các bản `UmaViewer` mới hơn đã đổi đúng những tệp mà bản vá sửa, nên bộ cài dừng ở lỗi lệch SHA-256 thay vì để lại một dự án vá dở.
- Bộ kit tự **tải đúng commit**, **xóa 101 tệp trùng lặp/cũ** theo `patches/delete_files.json` (thay cho việc dọn tay như bản tài liệu trước), **áp 64 bản vá** có kiểm chứng SHA-256 (chuẩn hóa LF), rồi **chép 166 tệp add-on** vào dự án.
- Tùy chọn của `setup-umayu-live.ps1`:

| Tham số | Việc nó làm |
|---|---|
| `-Build` | Gọi Unity ở batch mode để build `UmaYuLive.exe` |
| `-CleanBuild` | Xóa `*_DoNotShip`, `*_BackUpThisFolder*`, `*.pdb` sau khi build |
| `-PreserveLibrary` | Giữ cache `Library\` của Unity để build lại nhanh |
| `-SourceDir <path>` | Dùng thư mục `UmaViewer` có sẵn thay vì tải về |
| `-DryRun` | Chỉ kiểm SHA-256, không sửa tệp nào |
| `-CheckEnvironment` | Kiểm Unity Editor, module IL2CPP, VS C++ và khóa tệp output |

- `-Build` từ chối chạy khi thiếu module **Windows IL2CPP**, thiếu **Visual Studio 2022 C++** (dò qua `vswhere.exe`) hoặc khi `UmaYuLive.exe` trong thư mục build đang chạy — báo rõ cách khắc phục thay vì bắt đầu một lần build chắc chắn hỏng.
- **Lưu ý phần mềm diệt virus:** một số AV gắn cờ `Assets/Plugins/CySpringPlugin.dll` của `UmaViewer 07f82e9f`. Đó là DLL vật lý cũ của upstream (upstream đã thay ở commit sau), không phải mã của UmaYu; nếu bộ cài báo thiếu tệp này, thêm loại trừ cho thư mục build rồi chạy lại.

---

## 4. Các kịch bản mở rộng cho UmaYu

Bản fork `UmaYuLive` chứa các tệp bổ sung trong thư mục `Assets/Scripts/`:
- `UmaYuIpcServer.cs`: Máy chủ TCP loopback non-blocking, lắng nghe cổng cấu hình (mặc định 49513), xử lý các lệnh JSON v1 (`ping`, `load_song`, `set_lineup`, `play`, `pause`, `seek`, `stop`, `set_camera` với 5 chế độ: `auto`, `free`, `stage`, `fov`, `live`, `set_fx`, `screenshot`, `quit`) và truyền phát trạng thái định kỳ 250 ms.
- `UmaYuLiveBootstrap.cs`: Trình phân tích tham số dòng lệnh `--data-path`, `--region`, `--music-id`, `--lineup`, `--port` và điều phối chu trình nạp cảnh live tự động. Khi ở chế độ bridge (`IpcEnabled = true`), cửa sổ tự động ẩn toàn bộ canvas giao diện cũ và bỏ qua việc dựng các danh mục panel không cần thiết để vào thẳng live 3D sau khi nạp xong catalog.
- `UmaYuLiveUi.cs` (trong `Assets/Scripts/LiveToolBox/`): Bộ kit giao diện "UmaYu Live UI" và runtime 4 cột cho cả Live 3D (`UmaYuLiveUiRuntime`) lẫn giao diện Editor khi mở exe thủ công (`UmaYuLiveEditorUiRuntime`): dải biểu tượng 72px (Rail icon), sidebar điều hướng 260px (Column 2), vùng sân khấu 3D chính kèm thanh tiêu đề trên cùng (Column 3), và thanh chi tiết / điều khiển bên phải 300px (Column 4) theo bảng màu Dark chuẩn. Cung cấp cơ chế tự ẩn cho live concert, chuyển đổi module mượt mà cho editor, hỗ trợ đầy đủ 10 phân hệ, restyle uGUI procedural không phụ thuộc asset ngoài.
- `UmaYuSharedConfig.cs` (trong `Assets/Scripts/LiveToolBox/`): Trình quản lý cấu hình dùng chung giữa UmaYu và cửa sổ Unity runtime (`%APPDATA%\UmaYu\uma_yu_live.json`), điều phối đường dẫn ảnh chụp, tỷ lệ supersampling 1x/2x, coroutine chụp ảnh màn hình, mở nhanh thư mục trong Windows Explorer, và bộ nạp/cache ảnh nền tùy chỉnh (`unity_ui\splash.png`, `loading.png`, `boot.png`).
- `UmaYuSplash.cs` (trong `Assets/Scripts/LiveToolBox/`): Lớp phủ splash toàn màn hình khởi tạo trước khi nạp cảnh (`BeforeSceneLoad`), thay thế splash built-in của Unity bằng ảnh nền tùy chỉnh (hoặc nền tối Dark theme), wordmark "UMAYU LIVE", hiệu ứng skeleton shimmer và dòng chữ ghi công "Made with Unity"; tự động mờ dần và giải phóng khi cảnh live hoặc giao diện editor sẵn sàng.
- `UmaYuBootScreen.cs` (trong `Assets/Scripts/LiveToolBox/`): Lớp phủ màn hình nạp model và khởi tạo tài nguyên 4 cột chuẩn Dark theme, thay thế hoàn toàn `LoadingProgressPanel` cũ ở cả hai chế độ bridge và mở tay: dải icon Rail 72px, sidebar danh sách tiến trình nạp (Nhân vật, Đám đông, Trang phục, Sân khấu, Giao diện) kèm icon trạng thái sống động (✓ hoàn thành, ▶ đang chạy, ○ chờ), vùng trung tâm với empty state minh họa hoặc ảnh nền tùy chỉnh (`unity_ui\boot.png`), thanh scrub tiến trình mảnh kèm skeleton shimmer, và sidebar bên phải hiển thị thông số phiên làm việc. Tự động mờ dần và giải phóng khi hoàn tất nạp.
- `UmaYuLiveSkin.cs` (trong `Assets/Scripts/LiveToolBox/`): Lớp chuyển tiếp áp dụng bộ kit `UmaYuLiveUi` lên toàn bộ cụm điều khiển Live 3D khi nạp cảnh.
- `UmaYuLiveBuildScript.cs` (nằm trong `Assets/Editor/`): Kịch bản tự động hóa build batch IL2CPP cho Windows 64-bit.
- `UmaYuCuttCameraReport.cs` (nằm trong `Assets/Editor/`): Công cụ phân tích và trích xuất dữ liệu Cutt Timeline đa tầng (Editor-only), tự động giải nạp đệ quy AssetBundle từ dữ liệu game JP gốc (`son{id}_camera` -> `data` -> `cutt_son{id}`), xuất 5 tệp CSV thống kê (worksheets, camera pos, camera lookat, fov, camera switcher, formation frame 0) và báo cáo đối chứng toàn diện phục vụ chuẩn hóa hành vi camera.

### 4.1 Race 3D — đua trong mô phỏng (thư mục `Assets/Scripts/Race/`)

Đua 3D dùng **chính cửa sổ `UmaYuLive.exe`** này, nhưng mở ở **cổng race riêng** và ở chế độ phiên đua, không dùng chung socket với Live. Mười ba tệp trong `Assets/Scripts/Race/`:

- `UmaYuRaceController.cs`: phiên đua phía Unity — validate các lệnh `race_load`/`race_trace`/`race_start`/`race_pause`/`race_resume`/`race_seek`/`race_speed`/`race_audio`/`race_camera`/`race_close`, máy trạng thái `Idle/Loading/Ready/Playing/Paused/Finished/Closed`, giữ trace từng slot và phát `evt:race_ready`/`evt:race_trace_ack`/`evt:race_state` (250 ms)/`evt:race_progress`. Không mô phỏng vật lý: vị trí do Rust gửi sang.
- `UmaYuRaceAssets.cs`: đọc read-only các bảng `race`/`race_course_set`/`race_env_define`/`race_track`/`race_fence_set`/`race_player_camera`/`race_bgm*` từ `master.mdb`, phân giải prefab môi trường trường đua, cổng xuất phát, texture mặt sân và clip intro; asset thiếu được gom lại để báo về UmaYu thay vì làm hỏng phiên.
- `UmaYuRaceSceneBuilder.cs`: dựng và dọn cảnh đua (mesh đường chạy, prefab thời tiết/mùa, ánh sáng).
- `UmaYuRaceMaterials.cs`: gắn lại albedo mặt cỏ/đất, giữ hai layer lightmap `lm00`/`lm01`, chính sách LOD và độ hiện của renderer.
- `UmaYuRaceTrack.cs`: dựng đường chạy theo mét từ `course_layout` Rust (đoạn thẳng + cung), quy đổi làn, đặt 18 slot cổng và vạch đích.
- `UmaYuRaceField.cs`: nạp đủ 2–18 nhân vật qua `UmaViewerBuilder`, đặt lên cổng, chạy clip idle cổng → start → run → overrun, áp làn và tốc độ, báo pose error.
- `UmaYuRaceTrace.cs`: đệm trace 15 Hz mỗi uma (pos/speed/lane/hp, skill, finish time, order) và nội suy tuyến tính khi phát, không cấp phát mỗi frame.
- `UmaYuRaceCamera.cs` + `UmaYuRaceProceduralCamera.cs`: đạo diễn camera — thử bộ prefab `pfb_cam_race*` authored trước, nếu prefab không chứa camera (bản cài hiện tại) thì dùng thư viện 7 shot procedural (`entry-wide`, `gate-close`, `chase`, `side-pan`, `pack-wide`, `finish-line`, `winner`); vẫn nhận override `chase`/`wide`/`free`.
- `UmaYuRaceAudio.cs`: nhạc đua theo bảng `race_bgm`/`race_bgm_pattern` (pattern đầu cho nửa đầu, pattern hai cho nửa sau, cross-fade tại mốc `bgm_time_N`), tiếng cổng/fanfare của màn chào sân, nhạc kết quả; cue thiếu thì im lặng nhưng đồng hồ đua vẫn chạy.
- `UmaYuRaceIntro.cs`: đoạn mở đầu course bằng camera authored `anm_fan_race*_cam`; mức `movie` (USM) tự hạ cấp thành `camera` kèm lý do.
- `UmaYuRaceStaging.cs`: màn chào sân — `entry` (bảng danh sách + đếm ngược, luôn dùng được) hoặc `paddock` (prop authored, thiếu thì lùi về `entry` kèm lý do); `gate` bỏ qua chào sân.
- `UmaYuRaceResult.cs`: bảng kết quả 2D (thứ hạng, tên, thời gian) dựng bằng `UmaYuLiveUi`, vì bản cài không có prefab `raceresultboard*`.

Hai tệp có sẵn được mở rộng cho Race 3D: `UmaYuIpcServer.cs` thêm các `case "race_*"` chuyển thẳng cho `UmaYuRaceController`, và `Assets/Scripts/UmaDatabase/UmaDatabaseController.cs` thêm `ReadRaceTable` (whitelist bảng, chỉ `SELECT`) để đọc các bảng race ở trên.

---

## 5. Quy trình Build `UmaYuLive.exe`

### Cách 1: Một nút trong UmaYu (khuyến nghị)

**Cài đặt (⚙) → Âm thanh game → Cửa sổ Unity Live → 🚀 Thiết lập & build tự động (UmaYuLive)**:

1. Xem dải điều kiện: **Unity Editor** (kèm phiên bản), **module IL2CPP**, **VS C++ Build Tools**, `curl.exe`.
   Thiếu mục nào thì cài rồi bấm **↻ Kiểm tra lại**.
2. Bấm **⬇ Tự tải, vá & build**: UmaYu tải bộ add-on `Nyakij/UmaYuLive` và `UmaViewer @ 07f82e9f`, xác minh
   SHA-256 của cả 64 bản vá, xóa 101 tệp cũ, cài 166 tệp add-on, rồi gọi Unity ở chế độ batch để build
   `UmaYuLive.exe`. Thanh tiến trình hiện `Bước n/5`, số MB đã tải, đồng hồ, milestone build và log trực tiếp.
3. **🔧 Chỉ chuẩn bị dự án Unity** chạy 4 bước đầu rồi dừng — dùng khi bạn muốn tự mở dự án trong Unity Editor
   (Cách 3 bên dưới).
4. **■ Hủy** dừng ngay bản tải hoặc tiến trình `Unity.exe` đang chạy. Job vẫn tiếp tục khi bạn đóng Cài đặt
   hoặc đổi tab; xong việc sẽ có toast và `Đường dẫn tệp UmaYuLive.exe` được điền tự động.
5. Kết quả nằm trong `%LOCALAPPDATA%\UmaYu\umayulive\build\UmaYuLive.exe` (log ở `…\umayulive\build.log`,
   mở nhanh bằng **📄 Mở log build** / **📁 Mở thư mục làm việc**).

Mục **⚙ Tùy chọn nâng cao / Offline** trong cùng thẻ cho đổi đường dẫn `Unity.exe`, thư mục làm việc, trỏ vào
một bản clone `Nyakij/UmaYuLive` có sẵn trên máy (bỏ qua bước tải) và bật/tắt việc xóa tệp debug
(`*_DoNotShip`, `*_BackUpThisFolder*`, `*.pdb`) sau khi build thành công.

> [!NOTE]
> Nếu một bước tự động thất bại (mất mạng, thiếu công cụ, hoặc antivirus cách ly `CySpringPlugin.dll` của
> `UmaViewer 07f82e9f`), thẻ hiện lý do kèm gợi ý xử lý và **không** ghi đè đường dẫn `UmaYuLive.exe` đang dùng.
> Khi đó hãy dùng các cách thủ công bên dưới — chúng luôn hoạt động độc lập.

### Cách 2: Bộ add-on tự tải, vá và build (khuyến nghị)

1. Tải bộ kit [`Nyakij/UmaYuLive`](https://github.com/Nyakij/UmaYuLive).
2. Bấm đúp `Setup-UmaYuLive.bat` và chọn mục theo nhu cầu:
   - `[1]` tải `UmaViewer @ 07f82e9f`, áp 64 bản vá và cài add-on (chưa build).
   - `[2]` làm toàn bộ rồi build `UmaYuLive.exe` sạch (xóa PDB / `DoNotShip`).
   - `[3]` / `[4]` áp bản vá hoặc chỉ kiểm SHA-256 trên thư mục `UmaViewer` có sẵn.
   - `[5]` kiểm bộ công cụ build mà không sửa gì.
3. Kết quả nằm trong thư mục `work\UmaYuLiveBuild\` của bộ kit.

Lệnh tương đương khi chạy trong thư mục bộ kit:

```powershell
powershell -ExecutionPolicy Bypass -File .\setup-umayu-live.ps1 -PreserveLibrary -Build -CleanBuild
```

### Cách 3: Build từ giao diện Unity Editor

1. Mở Unity Hub, nhấn **Add** và trỏ đến thư mục dự án **đã được vá** (Cách 1 hoặc Cách 2 tạo ra).
2. Mở dự án bằng phiên bản Unity `2022.3.62f3` (hoặc `2022.3.62f1`).
3. Mở menu **File → Build Settings**.
4. Đảm bảo danh sách Scenes in Build chứa 2 scene:
   - `Assets/Scenes/Version2.unity` (vị trí 0)
   - `Assets/Scenes/LiveScene.unity` (vị trí 1)
5. Chọn nền tảng **Windows, Mac, Linux**, Target Platform **Windows**, Architecture **x86_64**.
6. Nhấn **Build**, chọn thư mục đầu ra (ví dụ `C:\Users\<Tên_người_dùng>\Documents\UmaYuLive\work\UmaYuLiveBuild`).

### Cách 4: Build tay bằng batch mode trên dự án đã vá

```powershell
$unityExe = "C:\Program Files\Unity\Hub\Editor\2022.3.62f3\Editor\Unity.exe"
$projectPath = "C:\Users\$env:USERNAME\Documents\UmaYuLive\work\UmaYuLive"
$outputPath = "C:\Users\$env:USERNAME\Documents\UmaYuLive\work\UmaYuLiveBuild"
$logPath = "$outputPath\build.log"

if (-not (Test-Path $outputPath)) { New-Item -ItemType Directory -Path $outputPath -Force }

& $unityExe -batchmode -quit `
  -projectPath $projectPath `
  -executeMethod UmaYuLiveBuildScript.BuildWindows64 `
  -buildOutput $outputPath `
  -logFile $logPath

Write-Host "Build hoàn tất với mã thoát: $LASTEXITCODE. Kiểm tra log tại $logPath"
```

---

## 6. Cấu hình tệp `Config.json`

Trong thư mục build (`UmaYuLiveBuild\`), sao chép hoặc tạo tệp `Config.json` cạnh `UmaYuLive.exe` với nội dung mẫu:

```json
{
  "MainPath": "C:\\Path\\To\\Umamusume\\umamusume_Data\\Persistent",
  "Region": "Jp",
  "WorkMode": "Default",
  "LiveMode": 1
}
```

- `MainPath`: Trỏ đến thư mục lưu trữ dữ liệu tải về của game (chứa tệp `meta`, thư mục `master/` và `dat/`).
- `Region`: `Global` hoặc `Jp`.
- `WorkMode`: Luôn đặt là `"Default"` để đọc trực tiếp dữ liệu game.
- `LiveMode`: Đặt `1` để hiển thị đủ số lượng vũ công theo kịch bản bài hát.
- `TargetFrameRate`: Giới hạn tốc độ khung hình (`30`, `60`, hoặc `120`, mặc định: `60`). Có thể điều chỉnh trực tiếp trong live 3D qua dropdown FPS.

---

## 7. Liên kết với UmaYu

1. Khởi động `umayu.exe`.
2. Mở **Cài đặt** (⚙) → trang **Âm thanh game**.
3. Mục **Cửa sổ Unity Live (3D)**:
   - Bật **Bật chế độ Unity Live khi xem concert**.
   - Ô **Đường dẫn tệp UmaYuLive.exe**: nhấn **📁 Browse…** (hộp thoại chạy nền, không treo app) và chọn tệp `UmaYuLive.exe` vừa build; đường dẫn được lưu ngay.
   - Kiểm tra cổng TCP (mặc định `49513`) rồi nhấn **🔌 Test connection**.
4. Thẻ **📖 Hướng dẫn: Cài đặt & build UmaYuLive (Live 3D & Race 3D)** trong cùng mục cho biết trạng thái
   bộ công cụ trên máy (Unity Editor + phiên bản, module IL2CPP, VS C++ Build Tools, `curl.exe`), có nút
   **↻ Kiểm tra lại**, liên kết tới Unity Hub, Visual Studio Build Tools, `katboi01/UmaViewer @ 07f82e9f`
   và `Nyakij/UmaYuLive`, cùng các bước thủ công ở trên. Thẻ cũng cho đổi **đường dẫn Unity Editor** và
   **thư mục làm việc** (mặc định `%LOCALAPPDATA%\UmaYu\umayulive`, hiển thị dung lượng còn trống).
5. Chuyển sang tab **🎬 Live** (`Ctrl+6`): chọn bài hát, cấu hình đội hình/trang phục trong Live Studio rồi
   nhấn **▶ Unity Live** để mở cửa sổ 3D.

> [!TIP]
> Thẻ **🚀 Thiết lập & build tự động (UmaYuLive)** ở cùng mục làm toàn bộ việc tải – vá – build ngay trong
> UmaYu (xem mục 5 cách 1). Nếu nó thất bại, thẻ hiện lý do cụ thể và đường dẫn `UmaYuLive.exe` bạn đang dùng
> vẫn được giữ nguyên — khi đó hãy build thủ công rồi chọn tệp như bước 3 ở trên.

---

## 8. Race 3D (đua 3 chiều trong mô phỏng)

Race 3D dùng cùng một `UmaYuLive.exe`, không cần build riêng và không cần cấu hình thêm đường dẫn. Cùng một tệp exe đó được UmaYu khởi chạy hai kiểu: cổng `49513` cho Live 3D và cổng `49514` cho Race 3D, nên hai phiên không tranh socket của nhau.

1. Build `UmaYuLive.exe` theo mục 5 (lệnh batch `UmaYuLiveBuildScript.BuildWindows64`), rồi chọn tệp đó ở **Cài đặt → Âm thanh game → Cửa sổ Unity Live → Đường dẫn tệp UmaYuLive.exe**. Cùng ô này dùng cho cả Live và Race 3D.
2. Trỏ **đường dẫn dữ liệu game** (Persistent) về bản cài Umamusume và chọn đúng region (Global/Jp) trong cùng trang Cài đặt.
3. Trong **Career → Race sim**, đặt hai build rồi bấm **▶ Run**: hộp thoại cho chọn **2D (in-app)** hoặc **3D (UmaYuLive)**, số uma của trường đua (2–18) và màn chào sân (Entry board / Paddock).
4. Chọn **3D** để UmaYu mở cửa sổ đua ở cổng `49514`, gửi `race_load` rồi stream trace từng uma. Dải điều khiển Race 3D xuất hiện theo **Cài đặt → Âm thanh game → Live control dock** (dock hoặc pop-up).

Các khóa cấu hình liên quan (`settings.json`, đều tùy chọn): `gamelive_race_enabled`, `gamelive_race_port` (mặc định `49514`), `gamelive_race_npc_count`, `gamelive_race_staging`, `gamelive_race_start_mode`, `gamelive_race_intro`, `gamelive_race_audio`, `gamelive_race_volume`. Cổng race phải khác cổng Live, nếu không hộp thoại sẽ chặn nút 3D và nói rõ lý do.

