# 核桃胶囊 — AI 协作入口

> 本仓库的强制规则位于 **`.trae-cn/rules/project_rules.md`**，由监工维护。
> **开工前必读该文件**，它包含：当前阶段、进行中的任务（T1 文字渲染）、冻结区、协议基线、依赖红线、工作纪律。

## 快速索引

| 用途 | 路径 |
|---|---|
| **强制规则（先读这个）** | `.trae-cn/rules/project_rules.md` |
| 当前施工任务书 | `docs/windows-screen/32-小屏主链路补齐任务书.md` |
| 最新验收意见 | `docs/windows-screen/33-第31号报告验收意见.md` |
| 架构总入口 | `docs/windows-screen/README.md` |
| 强制执行规范 | `docs/windows-screen/12-后续开发执行规范.md` |
| 依赖审批表 | `docs/windows-screen/13-第三方依赖审批表.md` |
| Windows API 授权 | `docs/windows-screen/15-Windows-API依赖申请.md` |
| 3.5 物理基线依据 | `docs/windows-screen/27-E1-3.5英寸屏幕尺寸与扫描方向对照测试报告.md` |
| 工程目录与打包流程 | `docs/40-工程目录与打包流程说明.md` |

## 三条最容易踩的线

1. **物理帧恒为 320×480 / RGB565LE / 帧头 `00 00 04 FD DF C5`**——480×320 已真机证明花屏，不得回退
2. **绝不发送 `0x79` / `0x6C` / `0x67`**——旧 PS 有花屏史
3. **不得引入任何新第三方 crate**——尤其字体类（`fontdb`/`rustybuzz`/`ab_glyph` 等已被 `13` 号驳回）；文字渲染走 GDI 字形轮廓路线

## 验证命令

```bash
cd windows-screen
cargo test --workspace
cargo fmt --all -- --check
cargo clippy --workspace --all-targets
cargo build --release -p screen-app
```
