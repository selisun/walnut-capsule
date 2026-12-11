# 小屏系统施工规则（监工下达，Trae 必读）

> 本文件是 `D:\nas胶囊` 项目的**强制规则**，由监工维护。
> 每次开工前先读本文件，再读任务书，然后开工。
> 权威文档顺序：本文件 → `docs/windows-screen/32-小屏主链路补齐任务书.md` → `docs/windows-screen/12-后续开发执行规范.md` → 其他编号报告。

---

## 1. 当前状态（监工维护，Trae 不要改本节）

| 项 | 值 |
|---|---|
| 阶段 | 第 32 号任务书施工期（T1 文字渲染 → T4 主循环） |
| 基线测试 | `cargo test --workspace` = **172 passed / 0 failed** |
| 目标 | 屏上出现**真实的中文数值**（CPU/内存/网络/磁盘），不是彩色方块 |
| 已批准依赖 | `tiny-skia`/`serde`/`serde_json`/`toml`（追认）；`windows` 0.58.0 的阶段 A 七项 + `Win32_Graphics_Gdi` + Pipes 三项 |
| 实施报告编号 | 从 **35** 起（32=任务书，33=验收意见，34=真机回归报告） |
| 验收方 | 监工（WorkBuddy）。Trae 提交后，监工复核代码 + 真机回归 |

---

## 2. 当前任务：T1 文字渲染（P0，最高优先）

**读 `docs/windows-screen/32-小屏主链路补齐任务书.md` §2 全文后再动手。**

### 2.1 T1 前置阻塞项（必须最先做）

`crates/screen-render/src/canvas.rs:79`：

```rust
let idx = (0 * 8 + 0) * 4;   // clippy::erasing_op 是 deny 级 → screen-render 的 lib test 编译不过
```

**改成 `let idx = 0;`。** 不修这条，Trae 新增的字体测试无法运行。

### 2.2 T1 技术路线（监工指定，不得自行更改）

GDI 字形轮廓 → tiny-skia 路径填充：

| 步骤 | API | 用途 |
|---|---|---|
| 1 | `CreateFontW` | 建立 HFONT（微软雅黑 / Bahnschrift） |
| 2 | `CreateCompatibleDC` + `SelectObject` | 离屏 DC |
| 3 | `GetGlyphOutlineW` | 取字形轮廓点 |
| 4 | 转 `tiny_skia::Path` | 交给 tiny-skia 填充 |
| 5 | `GetTextExtentPoint32W` | 文本量宽（截断/省略号） |

**依赖影响**：workspace `Cargo.toml` 的 `windows` feature 列表新增 `Win32_Graphics_Gdi`（**已获批**，见 `15` 号文档）。

### 2.3 T1 代码落点

- 新增 `crates/screen-render/src/font/mod.rs` — `GdiTextRenderer`
- 新增 `crates/screen-render/src/font/glyph.rs` — 字形缓存（`HashMap<char, GlyphOutline>`，按 (字体,字号) 缓存）
- 改 `crates/screen-render/src/text.rs` — **保留** `TextRenderer` trait 与 `UnavailableTextRenderer`（降级路径，不要删）；新增工厂 `create_text_renderer(spec) -> Result<Box<dyn TextRenderer>, RenderError>`
- 改 `crates/screen-render/src/pipeline.rs` — `render()` 的 `text` 参数签名**保持不变**（不破坏 172 个现有测试的调用）；新增 `render_with_metrics(...)`

### 2.4 T1 验收标准

- [ ] `cargo test --workspace` 通过，测试数 **≥ 172 + 12**
- [ ] 覆盖：字形缓存命中/未命中、超宽文本截断不越界、空串/超长串/emoji/代理对不 panic、`UnavailableTextRenderer` 仍返回 `TextUnavailable`
- [ ] `cargo fmt --all -- --check` 通过
- [ ] `cargo clippy --workspace --all-targets` 不再有 **error**（warning 可保留，须书面说明）
- [ ] `cargo build --release -p screen-app` 通过，报告 EXE 大小 + SHA256
- [ ] 提交 35 号实施报告，勾选任务书 §2.4 对应条目

### 2.5 T1 禁止事项

- ❌ **禁止引入 `fontdb` / `rustybuzz` / `ab_glyph` / `ttf-parser` / `swash`** —— 这是 `13` 号明确驳回项。T1 若在 GDI 字形 API、`tiny_skia::Path` 构造、字形缓存设计上受阻，**立即回报监工，不要自行绕过**
- ❌ 禁止 GPU / DirectWrite / Direct2D
- ❌ 禁止修改 `screen-core` 的 `TextRenderer` trait 签名
- ❌ 禁止修改 `screen-layout` 公开 API
- ❌ 禁止把字体文件打进安装包（用系统字体 `msyh.ttc` / `bahnschrift.ttf`）

---

## 3. 全局强制规则（所有任务适用）

### 3.1 冻结区（绝对禁止修改）

- `capsule/`（主客户端）
- `tools/nas-screen/`（含 `screen.ps1`）
- `nas/`（Go 采集服务）
- NAS API / Token / FPK 包结构 / Socket 权限 / 安装器 / 已归档发布包

### 3.2 协议基线（不可改）

- 物理帧恒为 **320×480**、**RGB565LE**、帧头 **`00 00 04 FD DF C5`**、**8192 分块**（37×8192 + 4096）
- 初始化：**2s → `0x6D` → 60ms → `0x6E(0)` → 60ms**；**只执行一次**，重连时才重做
- **绝不发送** `0x79` / `0x6C` / `0x67` / `0x6E(255)` / 任何未知字节
- **绝不用 480×320 物理帧**（E1-B 已真机证明花屏）

> ⚠️ **不得以「旧 PowerShell 能用」为理由回退到 480×320。** 监工已解出旧 PS 帧头公式（`tools/nas-screen/screen.ps1:489`）并核实：旧 PS 竖屏分支会 `RotateFlip(Rotate90)` 转成 480×320 后发送，**它恒发 480×320**——而该配置正是 E1-B 花屏的那个。所以「旧系统能用」这个前提存疑，旧系统竖屏模式很可能一直是花的。详见 `32` 号任务书 §0.1。

### 3.3 依赖红线

- 未在 `13` 号审批表标「已批准」的依赖，**不得出现在任何 `Cargo.toml`**
- 禁止引入：GPU 渲染、eframe/egui、Tauri/Electron/WebView/CEF、tokio、任何异步运行时
- 禁止引入新的第三方 crate（GDI 字形路线**不需要**任何新 crate）

### 3.4 数据与安全

- 小屏**不连接 NAS**、**不读 Token**、**不建立第二套凭据**
- IPC **禁止传输任何凭据**
- 日志不得出现 Token / 密码 / Authorization；IPC 日志只记 seq / 字节数
- 设备 Busy 时**不杀进程、不抢占、不重试风暴**（退避 ≥5s）
- **无设备时不得回退 COM3 或任何固定端口**
- 退出/崩溃**不残留句柄**

### 3.5 方向与旋转

- 用户维度：`orientation`（portrait/landscape）+ `flip`（normal/flipped），**两个独立维度**
- 物理输出恒 320×480；横屏逻辑 480×320 经**软件旋转**后发送
- 180° **不交换宽高**
- 方向切换**只重发完整帧**，不重开设备、不重复 init
- 180°/90°/270° 在真机验证通过前，**一律标注「未验证」**，不得写成「已支持」

### 3.6 git 与报告

- `windows-screen/crates/**`、`Cargo.toml`、`Cargo.lock` **必须纳入 git 跟踪**
  （监工已核实：当前整个 `windows-screen/` 未被跟踪；`capsule/src/` 已有 8 个源文件未跟踪导致干净克隆编不过的先例）
- `docs/` 不入库是既有内部约定，不影响源码入库
- 每个任务完成提交一份**编号实施报告**（格式对齐 30/31 号：结论 / 修改文件表 / 未修改清单 / 测试结果 / 构建检查 / 未解决项 / 边界确认），并更新 `docs/windows-screen/README.md` 目录表
- **报告不得把未验证项写成事实**；每条结论标注证据等级

---

## 4. 工作纪律

1. **一次只做一个任务**（T1 做完并验收，再做 T2；T1/T2/T3 可并行但要分清提交）
2. **每步都跑** `cargo test --workspace` + `cargo fmt --all -- --check` + `cargo clippy --workspace --all-targets`
3. **测试数必须增长**——新增功能却没有新测试 = 未完成
4. **发现与任务书冲突** → 停止、报告冲突、提替代方案，等监工裁定（`12` §9）
5. **受阻超过 30 分钟** → 回报监工，不要硬扛，也不要自行绕过禁令
6. **不得自行进行真机发送**——真机由监工执行（`25` 号逐项授权要求）
7. **不得自动进入下一个任务**——等监工验收意见

---

## 5. 监工验收方式

Trae 报告后，监工独立复核：

1. 亲跑 `cargo test --workspace` / `cargo fmt --check` / `cargo clippy` / `cargo build --release`
2. 核对 EXE 大小与 SHA256
3. 逐条比对任务书验收标准
4. 真机回归（R1–R8，含拔插恢复、占用不退让、无设备不空转）
5. 出验收意见；不合格**打回**，打回后不得自行重试超过 1 次，须先回报原因

---

**本文件由监工维护。Trae 不得修改本文件；有异议请回报，不要自行编辑。**
