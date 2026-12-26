package server

// indexHTML 是 NAS 端管理页（挂在飞牛统一网关的 unix socket 上，网关已校验登录态）。
// 功能：令牌展示/复制、网卡选择、网卡协商速率手动设置、令牌重置、运行日志。
// 布局：左侧菜单栏 + 右侧内容区，菜单随滚动高亮；电脑客户端引导到官网下载页。
// 纯静态内联资源，不引外部依赖，离线可用（外链下载除外）。
const indexHTML = `<!DOCTYPE html>
<html lang="zh-CN">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>核桃胶囊</title>
<style>
*{box-sizing:border-box}
html,body{height:100%}
body{margin:0;font:14px/1.6 -apple-system,"Segoe UI","Microsoft YaHei",sans-serif;color:#1f2937;background:linear-gradient(180deg,#f6f8fb 0,#eef1f6 100%);overflow:hidden}
.shell{display:flex;height:100vh}
/* 左侧菜单栏 */
.side{width:220px;flex:none;position:sticky;top:0;height:100vh;display:flex;flex-direction:column;padding:22px 14px 18px;background:rgba(255,255,255,.82);border-right:1px solid #e5e7eb;backdrop-filter:blur(6px)}
.brand{display:flex;align-items:center;gap:10px;padding:0 8px}
.brand .logo{font-size:17px;font-weight:700;letter-spacing:.5px;color:#111827}
#brandIcon{width:30px;height:30px;border-radius:9px;flex:none}
.menu{display:flex;flex-direction:column;gap:2px;margin-top:24px}
.menu a{display:flex;align-items:center;gap:10px;padding:9px 12px;border-radius:10px;color:#4b5563;font-size:14px;text-decoration:none;transition:background .15s,color .15s}
.menu a svg{width:17px;height:17px;flex:none;color:#94a3b8;transition:color .15s}
.menu a:hover{background:#eef2f7;color:#111827}
.menu a:hover svg{color:#64748b}
.menu a.active{background:#e8f0ff;color:#1d4ed8;font-weight:600}
.menu a.active svg{color:#1d4ed8}
/* 右侧内容区 */
.main{flex:1;min-width:0;height:100vh;overflow-y:auto;padding:26px 34px 60px}
.content{max-width:860px;margin:0 auto}
/* 分区：菜单切换显示，不再纵向铺开整页 */
.sec{display:none;margin-bottom:18px}
.sec.active{display:block}
/* 概览页 */
.ov-head{display:flex;align-items:flex-end;justify-content:space-between;gap:12px;margin-bottom:18px}
.ov-head h1{margin:0;font-size:24px;font-weight:700;letter-spacing:.3px;color:#111827}
.ov-head p{margin:4px 0 0;font-size:13px;color:#8a93a3}
button.refresh{display:inline-flex;align-items:center;gap:6px;background:#fff;border:1px solid #e5e7eb;color:#475569;padding:8px 14px;border-radius:10px;font-size:13px}
button.refresh:hover{background:#f8fafc;color:#111827}
button.refresh svg{width:14px;height:14px;flex:none}
.ov-hero{display:flex;align-items:center;gap:18px;padding:18px 22px;margin-bottom:16px;border:1px solid #d8ecdd;border-radius:16px;background:linear-gradient(90deg,#f2faf4,#f8fcf9)}
.ov-hero .ok{width:52px;height:52px;flex:none;border-radius:14px;background:#12463a;color:#fff;display:flex;align-items:center;justify-content:center;box-shadow:0 2px 6px rgba(18,70,58,.25)}
.ov-hero .ok svg{width:26px;height:26px}
.ov-hero .txt{flex:1;min-width:0}
.ov-hero h2{margin:0;font-size:19px;font-weight:700;color:#111827}
.ov-hero .sub{display:flex;align-items:center;gap:6px;margin-top:2px;font-size:12.5px;color:#6b7280}
.ov-hero .sub::before{content:'';width:7px;height:7px;border-radius:50%;background:#22c55e;flex:none}
.ov-hero .nums{display:flex;align-items:center;flex:none}
.ov-hero .num{padding:0 22px;border-left:1px solid #e2eee5;text-align:center}
.ov-hero .num:first-child{border-left:0}
.ov-hero .num .k{font-size:12px;color:#8a93a3}
.ov-hero .num .v{font-size:20px;font-weight:700;line-height:1.3;color:#111827}
.ov-hero .num .v small{margin-left:2px;font-size:12px;font-weight:600;color:#6b7280}
.ov-hero.err{border-color:#f3d5d5;background:linear-gradient(90deg,#fdf3f3,#fefafa)}
.ov-hero.err .ok{background:#7f1d1d;box-shadow:0 2px 6px rgba(127,29,29,.25)}
.ov-hero.err .sub::before{background:#ef4444}
.ov-grid{display:grid;grid-template-columns:repeat(3,minmax(0,1fr));gap:14px}
.ov-card{display:flex;flex-direction:column;background:#fff;border:1px solid #e8ebf0;border-radius:14px;padding:16px 16px 14px;box-shadow:0 1px 3px rgba(0,0,0,.03)}
.ov-card header{display:flex;align-items:center;justify-content:space-between;margin-bottom:10px}
.ov-card h3{margin:0;font-size:14.5px;font-weight:700;color:#111827}
.ov-card header svg{width:16px;height:16px;color:#9aa3b2}
.ov-row{display:flex;align-items:center;justify-content:space-between;gap:10px;padding:7px 0;font-size:13px;color:#6b7280}
.ov-row .k{display:flex;align-items:center;gap:7px;min-width:0}
.ov-row .k svg{width:14px;height:14px;flex:none;color:#a3abba}
.mini-dot{width:7px;height:7px;flex:none;border-radius:50%;background:#22c55e}
.mini-dot.off{background:#cbd5e1}
#ovClientName{min-width:0;overflow:hidden;text-overflow:ellipsis;white-space:nowrap}
.ov-row .v{color:#111827;font-weight:600;text-align:right;word-break:break-all}
.ov-row .v.ok{color:#15803d}
.ov-row .v.bad{color:#b91c1c}
.host-name{display:flex;align-items:center;gap:5px;justify-content:flex-end;min-width:0}
.host-name span{overflow:hidden;text-overflow:ellipsis;white-space:nowrap}
button.copy-mini{flex:none;padding:2px;border-radius:5px;background:none;color:#a3abba;line-height:0}
button.copy-mini:hover{background:#eef2f7;color:#475569}
button.copy-mini svg{width:13px;height:13px}
.gpu-box{display:flex;align-items:center;gap:9px;margin:2px 0 10px;padding:9px 11px;border:1px solid #e1efe6;border-radius:10px;background:#f3faf5}
.gpu-box .tag{flex:none;font-size:11px;font-weight:700;color:#15803d;background:#dcf3e3;border-radius:6px;padding:3px 7px}
.gpu-box .t{font-size:12.5px;font-weight:600;color:#374151;white-space:nowrap}
.gpu-box .s{margin-left:auto;display:flex;align-items:center;gap:5px;font-size:12px;font-weight:600;color:#15803d;white-space:nowrap}
.gpu-box .s::before{content:'';width:6px;height:6px;border-radius:50%;background:#22c55e}
.gpu-box .s.bad{color:#b45309}
.gpu-box .s.bad::before{background:#f59e0b}
.ov-big{font-size:26px;font-weight:700;line-height:1.1;color:#111827}
.ov-big small{margin-left:5px;font-size:12.5px;font-weight:500;color:#8a93a3}
.ov-note{margin-top:auto;padding:9px 11px;border-radius:9px;background:#f6f7f9;font-size:12px;line-height:1.6;color:#8a93a3}
.ov-foot{margin-top:26px;text-align:center;font-size:12px;color:#aab1bd}
/* 卡片 */
.card{background:#fff;border:1px solid #e5e7eb;border-radius:14px;padding:18px 20px;box-shadow:0 1px 3px rgba(0,0,0,.04)}
.card h2{display:flex;align-items:center;gap:8px;margin:0 0 6px;font-size:15px;font-weight:700;color:#111827}
.card h2 .ic{width:18px;height:18px;color:#1e90ff;flex:none}
.hint{margin:0 0 12px;color:#6b7280;font-size:13px}
.hint.small{font-size:12px;margin-top:10px;color:#9ca3af}
/* 下载提示：未签名 exe 的安全说明 */
.notice{margin-top:10px;padding:10px 12px;border:1px solid #fde68a;background:#fffbeb;border-radius:10px;color:#92400e;font-size:12px;line-height:1.7}
.notice b{color:#92400e}
/* 令牌与安全 */
.tok-main{background:linear-gradient(180deg,#f7fbf8,#fff 140px);border-color:#e3ece6}
.tok-card-head{display:flex;align-items:center;gap:12px;margin-bottom:16px}
.tok-card-head .ic{width:42px;height:42px;flex:none;border-radius:12px;background:#12463a;color:#fff;display:flex;align-items:center;justify-content:center;box-shadow:0 2px 6px rgba(18,70,58,.22)}
.tok-card-head .ic svg{width:20px;height:20px}
.tok-card-head h2{display:block;margin:0;font-size:16px;font-weight:700;color:#111827}
.tok-card-head p{margin:2px 0 0;font-size:12.5px;color:#8a93a3}
.token-row{display:flex;gap:10px;align-items:center}
.tok-field{flex:1;min-width:0;display:flex;align-items:center;gap:9px;height:44px;padding:0 13px;border:1px solid #e0e4ea;border-radius:10px;background:#fff}
.tok-field svg{width:16px;height:16px;flex:none;color:#9aa3b2}
code#tokenText{flex:1;min-width:0;font:14px/1.4 ui-monospace,Consolas,monospace;color:#111827;background:none;border:0;padding:0;overflow:hidden;text-overflow:ellipsis;white-space:nowrap;user-select:all}
button.tok-show,button.tok-copy{height:44px;padding:0 20px;font-size:13.5px;border-radius:10px}
button.tok-show{background:#fff;border:1px solid #e0e4ea;color:#374151}
button.tok-show:hover{background:#f8fafc;color:#111827}
button.tok-copy{background:#12463a}
button.tok-copy:hover{background:#0e392f}
.tok-note{display:flex;align-items:flex-start;gap:7px;margin:13px 0 0;font-size:12.5px;line-height:1.6;color:#8a93a3}
.tok-note svg{width:14px;height:14px;flex:none;margin-top:2px}
.tok-grid{display:grid;grid-template-columns:1fr 1fr;gap:14px;margin-top:14px}
.tok-panel{background:#fff;border:1px solid #e8ebf0;border-radius:14px;padding:16px 18px}
.tok-panel header{display:flex;align-items:center;justify-content:space-between;margin-bottom:13px}
.tok-panel h3{margin:0;font-size:14px;font-weight:700;color:#111827}
.tok-panel header svg{width:16px;height:16px;color:#9aa3b2}
.tok-steps,.tok-checks{display:flex;flex-direction:column;gap:12px}
.tok-step{display:flex;align-items:center;gap:10px;font-size:13px;color:#475569}
.tok-step .n{width:22px;height:22px;flex:none;display:flex;align-items:center;justify-content:center;border-radius:6px;background:#f1f3f7;font-size:11.5px;font-weight:700;color:#9aa3b2}
.tok-step b{color:#111827;font-weight:600}
.tok-check{display:flex;align-items:center;gap:9px;font-size:13px;color:#475569}
.tok-check svg{width:15px;height:15px;flex:none;color:#15803d}
.tok-reset{display:flex;align-items:center;gap:12px;margin-top:14px;padding:14px 16px;background:#fdf4f4;border:1px solid #f5dcdc;border-radius:14px}
.tok-reset .ic{width:38px;height:38px;flex:none;border-radius:10px;background:#fbe4e4;color:#dc2626;display:flex;align-items:center;justify-content:center}
.tok-reset .ic svg{width:19px;height:19px}
.tok-reset .txt{flex:1;min-width:0}
.tok-reset h3{margin:0;font-size:14px;font-weight:700;color:#8f2222}
.tok-reset p{margin:2px 0 0;font-size:12.5px;color:#a37575}
.tok-reset button{flex:none;height:40px;padding:0 20px;border-radius:10px}
/* 连接管理 */
.cl-stats{display:grid;grid-template-columns:repeat(3,minmax(0,1fr));gap:14px;margin-bottom:16px}
.cl-stat{display:flex;align-items:center;gap:12px;padding:16px 18px;background:#fff;border:1px solid #e8ebf0;border-radius:14px;box-shadow:0 1px 3px rgba(0,0,0,.03)}
.cl-stat .ic{width:40px;height:40px;flex:none;border-radius:11px;display:flex;align-items:center;justify-content:center}
.cl-stat .ic svg{width:19px;height:19px}
.cl-stat .ic.green{background:#e8f5ed;color:#15803d}
.cl-stat .ic.blue{background:#e9f1fb;color:#2563eb}
.cl-stat .ic.orange{background:#fdf0e6;color:#c2410c}
.cl-stat .k{font-size:12px;color:#8a93a3}
.cl-stat .v{font-size:20px;font-weight:700;line-height:1.3;color:#111827}
.cl-stat .v small{font-size:13px;font-weight:600;color:#475569;margin-left:2px}
.cl-card-head{display:flex;align-items:center;justify-content:space-between;margin:0 0 4px}
.cl-card-head h3{margin:0;font-size:15px;font-weight:700;color:#111827}
.cl-card-head svg{width:16px;height:16px;color:#9aa3b2}
.dev-cell{display:flex;align-items:center;gap:10px}
.dev-cell .ic{width:31px;height:31px;flex:none;border-radius:8px;background:#f1f3f7;color:#6b7280;display:flex;align-items:center;justify-content:center}
.dev-cell .ic svg{width:16px;height:16px}
.dev-cell .dev{display:block;line-height:1.35}
.pill-ok{display:inline-block;background:#e8f5ed;color:#15803d;font-weight:600;font-size:12px;border-radius:999px;padding:2px 9px}
.tbl th.act{text-align:right}
button.tiny.line{background:#fff;border:1px solid #e0e4ea;color:#374151}
button.tiny.line:hover{background:#f8fafc;color:#111827}
/* 网络接口 */
.ne-stats{display:grid;grid-template-columns:1fr 1fr;gap:14px;margin-bottom:16px}
.ne-stat{display:flex;align-items:center;gap:12px;padding:15px 18px;border:1px solid #dfeae3;border-radius:16px;background:linear-gradient(120deg,#f3faf5,#f9fcfb)}
.ne-stat .ic{width:38px;height:38px;flex:none;border-radius:10px;background:#12463a;color:#fff;display:flex;align-items:center;justify-content:center;box-shadow:0 2px 6px rgba(18,70,58,.2)}
.ne-stat .ic svg{width:18px;height:18px}
.ne-stat .k{font-size:12px;color:#8a93a3}
.ne-stat .v{font-size:19px;font-weight:700;line-height:1.3;color:#111827}
.ne-grid{display:grid;grid-template-columns:1fr 1fr;gap:14px}
.ne-card{background:#fff;border:1px solid #e8ebf0;border-radius:14px;padding:16px 18px}
.ne-head{display:flex;align-items:center;gap:9px;margin-bottom:6px}
.ne-head h3{margin:0;font-size:14px;font-weight:700;color:#111827}
.ne-num{width:23px;height:23px;flex:none;border-radius:7px;background:#eef1f5;font-size:11.5px;font-weight:700;color:#12463a;display:flex;align-items:center;justify-content:center}
.ne-card .hint{margin:0 0 13px}
.ne-label{display:block;margin:0 0 7px;font-size:12.5px;color:#6b7280}
.ne-row{display:flex;gap:10px;align-items:center}
.ne-field{flex:1;min-width:0;display:flex;align-items:center;gap:8px;height:44px;padding:0 12px;border:1px solid #e0e4ea;border-radius:10px;background:#fff}
.ne-field select,.ne-field input,.ne-field input[type=number]{flex:1;min-width:0;border:0;border-radius:0;padding:0;height:100%;font-size:14px;background:none;color:#111827;box-shadow:none}
.ne-field select:focus,.ne-field input:focus{outline:none}
.ne-field .unit{flex:none;font-size:12.5px;color:#9aa3b2}
button.ne-save{flex:none;height:44px;padding:0 20px;border-radius:10px;background:#12463a;font-size:13.5px}
button.ne-save:hover{background:#0e392f}
.ne-note{display:flex;align-items:flex-start;gap:7px;margin:12px 0 0;font-size:12.5px;line-height:1.6;color:#8a93a3}
.ne-note svg{width:14px;height:14px;flex:none;margin-top:2px}
/* 电脑客户端 */
.cli-card{background:#fff;border:1px solid #e8ebf0;border-radius:14px;padding:18px 20px}
.cli-head{display:flex;align-items:center;gap:10px;margin-bottom:10px}
.cli-head .ic{width:34px;height:34px;flex:none;border-radius:9px;background:#e8f5ed;color:#15803d;display:flex;align-items:center;justify-content:center}
.cli-head .ic svg{width:17px;height:17px}
.cli-head h3{margin:0;font-size:14.5px;font-weight:700;color:#111827}
.cli-desc{margin:0 0 14px;font-size:13px;line-height:1.75;color:#6b7280}
.cli-box{display:flex;align-items:center;gap:14px;padding:13px 16px;background:#f8fafb;border:1px solid #eef1f5;border-radius:11px}
.cli-box .t{flex:1;min-width:0}
.cli-box .t b{display:block;font-size:14px;font-weight:700;color:#111827}
.cli-box .t span{display:block;margin-top:2px;font-size:12.5px;color:#8a93a3}
.btn-dark{display:inline-block;border-radius:10px;padding:10px 20px;font-size:13.5px;background:#12463a;color:#fff;text-decoration:none;white-space:nowrap;transition:background .15s}
.btn-dark:hover{background:#0e392f}
.cli-warn{margin-top:14px;padding:16px 18px;background:#fffaef;border:1px solid #f6e3bd;border-radius:14px}
.cli-warn .h{display:flex;align-items:center;gap:8px;margin:0 0 10px;font-size:14.5px;font-weight:700;color:#b45309}
.cli-warn .h svg{width:17px;height:17px;flex:none}
.cli-warn ul{margin:0;padding:0;list-style:none;display:flex;flex-direction:column;gap:8px}
.cli-warn li{position:relative;padding-left:14px;font-size:12.8px;line-height:1.7;color:#8a6a35}
.cli-warn li::before{content:'';position:absolute;left:0;top:8px;width:5px;height:5px;border-radius:50%;background:#d97706}
.cli-warn b{color:#92400e;font-weight:700}
/* 关于 */
.ab-hero{display:flex;align-items:center;gap:18px;flex-wrap:wrap;padding:24px 26px;background:linear-gradient(120deg,#f3faf5,#f9fcfb);border:1px solid #dceade;border-radius:16px;margin-bottom:16px}
.ab-icon{width:64px;height:64px;flex:none;border-radius:16px;overflow:hidden;background:#12463a;display:flex;align-items:center;justify-content:center;color:#fff;font-size:26px;font-weight:700}
.ab-icon img{width:100%;height:100%;object-fit:cover;display:block}
.ab-body{display:flex;flex-direction:column;gap:8px;min-width:0}
.ab-name{display:flex;align-items:center;gap:10px;flex-wrap:wrap}
.ab-name h2{margin:0;font-size:24px;font-weight:700;color:#111827}
.ab-ver{padding:3px 10px;border-radius:999px;background:#fff;border:1px solid #dceade;color:#15803d;font-size:12px;font-weight:600}
.ab-side{margin-left:auto;flex:none;padding:5px 14px;border-radius:999px;background:#eef7f1;border:1px solid #d6e9dc;color:#15803d;font-size:12.5px;font-weight:600}
.ab-meta{display:flex;align-items:center;gap:10px;flex-wrap:wrap;font-size:12.5px;color:#6b7280}
.ab-grid{display:grid;grid-template-columns:1fr 1fr;gap:16px}
.ab-card{display:flex;flex-direction:column;gap:12px;padding:18px 20px;min-height:96px;background:#fff;border:1px solid #e8ebf0;border-radius:14px}
.ab-lbl{display:flex;align-items:center;gap:6px;font-size:11.5px;color:#9ca3af}
.ab-lbl svg{width:13px;height:13px;flex:none;color:#9ca3af}
.ab-row{display:flex;align-items:center;gap:8px}
.ab-val{font-size:14.5px;color:#111827}
.ab-flex{flex:1;min-width:0}
.ab-link-teal{color:#0f766e;font-size:13.5px;text-decoration:none;border-bottom:1px solid #b7e0d6;padding-bottom:1px;word-break:break-all}
.ab-link-teal:hover{color:#0b5f58}
.ab-btn{width:30px;height:30px;flex:none;margin-left:auto;padding:0;border:1px solid #e2e8f0;border-radius:9px;background:#fff;color:#12463a;display:flex;align-items:center;justify-content:center;cursor:pointer;text-decoration:none;transition:background .15s,border-color .15s}
.ab-btn:hover{background:#f1f7f3;border-color:#cfe3d7}
.ab-btn svg{width:15px;height:15px;flex:none}
button{border:0;border-radius:8px;padding:9px 16px;font-size:14px;background:#2563eb;color:#fff;cursor:pointer;transition:background .15s}
button:hover{background:#1d4ed8}
button.danger{background:#dc2626}
button.danger:hover{background:#b91c1c}
button.ghost{background:#eef2ff;color:#3730a3}
button.ghost:hover{background:#e0e7ff}
button.small{padding:6px 12px;font-size:13px}
.btn{display:inline-block;border-radius:8px;padding:9px 16px;font-size:14px;background:#2563eb;color:#fff;cursor:pointer;text-decoration:none;transition:background .15s;white-space:nowrap}
.btn:hover{background:#1d4ed8}
.row{display:flex;gap:10px;align-items:center;flex-wrap:wrap}
select{flex:1;min-width:0;padding:9px 12px;border:1px solid #d1d5db;border-radius:8px;font-size:14px;background:#fff}
input[type=number]{flex:1;min-width:0;padding:9px 12px;border:1px solid #d1d5db;border-radius:8px;font-size:14px;background:#fff;color:#1f2937}
/* 运行日志 */
.log-head{display:flex;align-items:center;justify-content:space-between;gap:12px}
.log-head .t{display:flex;align-items:center;gap:8px}
.log-head .t svg{width:16px;height:16px;color:#111827}
.log-head h3{margin:0;font-size:14.5px;font-weight:700;color:#111827}
.log-state{display:flex;align-items:center;gap:6px;font-size:12.5px;color:#9aa3b2}
.log-state::before{content:'';width:7px;height:7px;flex:none;border-radius:50%;background:#cbd5e1}
.log-state.ok{color:#15803d}
.log-state.ok::before{background:#22c55e}
.log-state.bad{color:#b91c1c}
.log-state.bad::before{background:#ef4444}
.log-panel{display:flex;flex-direction:column;margin-top:14px;padding:14px;background:#0c1424;border-radius:12px;min-height:360px;max-height:calc(100vh - 260px);overflow:auto}
pre#logText{display:none;flex:1;margin:0;padding:0;background:none;color:#c9d6ee;font:12px/1.6 ui-monospace,Consolas,monospace;white-space:pre-wrap;word-break:break-word}
.log-empty{flex:1;display:flex;flex-direction:column;align-items:center;justify-content:center;text-align:center;padding:36px 12px}
.log-empty .ic{width:52px;height:52px;border-radius:13px;background:#1a2436;color:#8b96ab;display:flex;align-items:center;justify-content:center;margin-bottom:14px}
.log-empty .ic svg{width:24px;height:24px}
.log-empty h4{margin:0;font-size:14.5px;font-weight:700;color:#e5e9f2}
.log-empty p{margin:5px 0 16px;font-size:12.5px;color:#8b96ab}
button.log-refresh{background:#12463a;color:#fff;padding:8px 16px;border-radius:8px;font-size:13px}
button.log-refresh:hover{background:#0e392f}
button.refresh.green{background:#eaf5ee;border:1px solid #d7ebdf;color:#15803d}
button.refresh.green:hover{background:#e1f1e7;color:#12463a}
/* 连接管理：在线电脑端表格 */
.tbl{width:100%;border-collapse:collapse;font-size:13px}
.tbl th{text-align:left;font-weight:600;color:#6b7280;padding:8px 10px;border-bottom:1px solid #eef1f5;white-space:nowrap}
.tbl td{padding:10px;border-bottom:1px solid #f3f4f6;vertical-align:middle}
.tbl tr:last-child td{border-bottom:0}
.tbl .mono{font-family:ui-monospace,Consolas,monospace;font-size:12px;color:#475569}
.tbl .dev{font-weight:600;color:#111827}
.tbl .sub{display:block;font-weight:400;font-size:12px;color:#9ca3af}
.act{display:flex;gap:6px;justify-content:flex-end}
button.tiny{padding:4px 10px;font-size:12px;border-radius:7px}
.empty{padding:18px 4px;color:#9ca3af;font-size:13px}
.blocked{margin-top:10px;display:flex;flex-direction:column;gap:8px}
.blocked .rowline{display:flex;align-items:center;gap:10px;font-size:13px;color:#475569}
.chip-ip{font-family:ui-monospace,Consolas,monospace;font-size:12px;background:#f3f4f6;border-radius:6px;padding:2px 8px}
.toast{position:fixed;left:50%;bottom:28px;transform:translateX(-50%);background:#111827;color:#fff;padding:9px 16px;border-radius:8px;font-size:13px;opacity:0;transition:opacity .2s;pointer-events:none;box-shadow:0 4px 12px rgba(0,0,0,.2);z-index:10}
.toast.show{opacity:1}
.bridge-bar{position:fixed;top:0;left:0;right:0;display:none;align-items:center;gap:10px;padding:8px 16px;background:#1d4ed8;color:#fff;font-size:13px;z-index:20;box-shadow:0 2px 8px rgba(0,0,0,.18)}
.bridge-bar .dot{width:8px;height:8px;border-radius:50%;background:#93c5fd;flex:none}
.bridge-bar .txt{flex:1;min-width:0}
.bridge-bar button{flex:none;background:rgba(255,255,255,.16);color:#fff;border:1px solid rgba(255,255,255,.35);border-radius:7px;padding:4px 10px;font-size:12px;cursor:pointer}
.bridge-bar button:hover{background:rgba(255,255,255,.28)}
.bridge-bar.err{background:#b91c1c}
body.bridge-mode .shell,body.bridge-mode .bridge-bar{display:none!important}
.bm{position:fixed;inset:0;display:flex;align-items:center;justify-content:center;padding:24px;background:linear-gradient(160deg,#f0fdf4,#ecfeff);z-index:30}
.bm.hide{display:none}
.bm-card{width:min(420px,100%);background:#fff;border:1px solid #e5e7eb;border-radius:18px;box-shadow:0 12px 32px rgba(15,23,42,.10);padding:34px 28px 26px;text-align:center}
.bm-card img{width:56px;height:56px;border-radius:14px;margin-bottom:14px}
.bm-card h2{margin:0 0 18px;font-size:18px;color:#111827}
.bm-state{display:inline-flex;align-items:center;gap:8px;font-size:14px;color:#1d4ed8;background:#eff6ff;border-radius:12px;padding:9px 16px;line-height:1.5;text-align:left}
.bm-state .dot{width:8px;height:8px;border-radius:50%;background:currentColor;flex:none;animation:bmPulse 1.2s ease-in-out infinite}
.bm.ok .bm-state{color:#15803d;background:#f0fdf4}
.bm.ok .bm-state .dot{animation:none}
.bm.err .bm-state{color:#b91c1c;background:#fef2f2}
.bm.err .bm-state .dot{animation:none}
@keyframes bmPulse{0%,100%{opacity:.35}50%{opacity:1}}
.bm-hint{margin-top:16px;font-size:12px;color:#9ca3af;line-height:1.6}
.bm-btn{margin-top:22px;background:#fff;color:#475569;border:1px solid #e5e7eb;border-radius:8px;padding:7px 16px;font-size:13px;cursor:pointer}
.bm-btn:hover{background:#f8fafc}
@media (max-width:900px){
  .shell{display:flex;flex-direction:column;height:100vh}
  .side{width:auto;height:auto;position:static;z-index:5;flex:none;flex-direction:row;align-items:center;gap:12px;padding:10px 14px;border-right:0;border-bottom:1px solid #e5e7eb;overflow:hidden}
  .brand{padding:0;flex:none}
  .brand .logo{display:none}
  .menu{flex-direction:row;margin:0;overflow-x:auto;flex:1;scrollbar-width:none}
  .menu::-webkit-scrollbar{display:none}
  .menu a{white-space:nowrap;padding:7px 10px}
  .main{flex:1;height:auto;overflow-y:auto;padding:16px 14px 48px}
  .ov-head{margin-bottom:14px}
  .ov-head h1{font-size:20px}
  .ov-hero{flex-wrap:wrap;gap:14px;padding:16px}
  .ov-hero .nums{width:100%;justify-content:space-between;padding-top:12px;border-top:1px solid #e2eee5}
  .ov-hero .num{flex:1;padding:0 8px}
  .ov-grid{grid-template-columns:1fr}
  .token-row{flex-wrap:wrap}
  .tok-field{min-width:200px}
  .tok-grid{grid-template-columns:1fr}
  .cl-stats{grid-template-columns:1fr}
  .ne-stats,.ne-grid{grid-template-columns:1fr}
  .cli-box{flex-direction:column;align-items:stretch}
  .btn-dark{text-align:center}
  .ab-grid{grid-template-columns:1fr}
}
/* 窄屏：在线连接表格改为卡片式行，避免操作列被横向截断 */
@media (max-width:700px){
  .tbl,.tbl tbody{display:block;width:100%}
  .tbl thead{display:none}
  .tbl tr{display:block;border:1px solid #eef1f5;border-radius:10px;padding:10px 12px;margin-bottom:10px}
  .tbl tr:last-child{margin-bottom:0}
  .tbl td{display:flex;justify-content:space-between;align-items:center;gap:12px;border:0;padding:3px 0}
  .tbl td::before{content:attr(data-label);color:#9ca3af;font-size:12px;flex:none}
  .tbl td.actcell{justify-content:flex-end;padding-top:8px}
  .tbl td.actcell::before{content:none}
  .tbl td .sub{text-align:right}
  .tbl td.value{text-align:right}
}
/* 外网连接卡片 */
.ext-card{padding:0;overflow:hidden}
.ext-head{display:flex;align-items:center;justify-content:space-between;gap:12px;padding:16px 20px;border-bottom:1px solid #eef1f5}
.ext-title{display:flex;align-items:center;gap:12px;min-width:0}
.ext-title .ic{width:42px;height:42px;flex:none;border-radius:12px;background:#12463a;color:#fff;display:flex;align-items:center;justify-content:center;box-shadow:0 2px 6px rgba(18,70,58,.22)}
.ext-title .ic svg{width:20px;height:20px}
.ext-title h2{margin:0;font-size:16px;font-weight:700;color:#111827}
.ext-badge{display:inline-flex;align-items:center;gap:6px;flex:none;padding:4px 12px;border-radius:999px;font-size:12.5px;font-weight:600;background:#e8f5ed;color:#15803d}
.ext-badge::before{content:'';width:7px;height:7px;border-radius:50%;background:#16a34a;flex:none}
.ext-badge.off{background:#f1f3f7;color:#64748b}
.ext-badge.off::before{background:#94a3b8}
.ext-body{display:flex;align-items:center;justify-content:space-between;gap:16px;padding:16px 20px 0}
.ext-info{min-width:0}
.ext-info label{display:block;font-size:14px;font-weight:600;color:#111827;cursor:pointer}
.ext-desc{margin:4px 0 0;font-size:12.5px;line-height:1.6;color:#6b7280}
.switch{position:relative;flex:none;width:46px;height:26px;cursor:pointer}
.switch input{position:absolute;opacity:0;width:0;height:0}
.switch .track{position:absolute;inset:0;border-radius:999px;background:#cbd5e1;transition:background .18s}
.switch .thumb{position:absolute;top:3px;left:3px;width:20px;height:20px;border-radius:50%;background:#fff;box-shadow:0 1px 2px rgba(0,0,0,.25);transition:transform .18s}
.switch input:checked + .track{background:#15803d}
.switch input:checked + .track .thumb{transform:translateX(20px)}
.switch input:disabled + .track{opacity:.6}
.switch input:focus-visible + .track{outline:2px solid #86c9a6;outline-offset:2px}
.ext-status{display:flex;align-items:center;gap:8px;margin:14px 20px 0;padding:10px 12px;border-radius:10px;font-size:12.5px;font-weight:600;background:#eef7f1;border:1px solid #d5eadc;color:#15803d}
.ext-status::before{content:'✓';flex:none;font-weight:700}
.ext-status.off{background:#f6f7f9;border-color:#e5e8ee;color:#64748b}
.ext-status.off::before{content:'–'}
.ext-status.pending{background:#f6f7f9;border-color:#e5e8ee;color:#64748b}
.ext-status.pending::before{content:'…'}
.ext-status.err{background:#fdf4f4;border-color:#f5dcdc;color:#b91c1c}
.ext-status.err::before{content:'!'}
.ext-help{margin:12px 20px 18px;font-size:12px;line-height:1.7;color:#9aa3b2}
</style>
</head>
<body>
<div class="bridge-bar" id="bridgeBar"><span class="dot"></span><span class="txt" id="bridgeText"></span><button type="button" id="bridgeStop">结束连接</button></div>
<div class="bm hide" id="bridgeMode">
  <div class="bm-card">
    <img src="api/icon" alt="核桃胶囊" onerror="this.style.display='none'">
    <h2>核桃胶囊 · 外网连接确权</h2>
    <div class="bm-state"><span class="dot"></span><span id="bmText">正在确认飞牛登录状态…</span></div>
    <div class="bm-hint" id="bmHint">请保持本页面打开，确权完成后电脑端会自动接管连接。</div>
    <button type="button" class="bm-btn" id="bmStop">结束连接</button>
  </div>
</div>
<div class="shell">
<aside class="side">
  <div class="brand"><img id="brandIcon" src="api/icon" alt="核桃胶囊" onerror="this.style.display='none'"><span class="logo">核桃胶囊</span></div>
  <nav class="menu" id="menu">
    <a href="#overview" class="active"><svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><rect x="3" y="3" width="7" height="9" rx="1"/><rect x="14" y="3" width="7" height="5" rx="1"/><rect x="14" y="12" width="7" height="9" rx="1"/><rect x="3" y="16" width="7" height="5" rx="1"/></svg>概览</a>
    <a href="#security"><svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M12 2 3 6v6c0 5 3.8 8.7 9 10 5.2-1.3 9-5 9-10V6z"/><path d="M12 8v4m0 3h.01"/></svg>令牌与安全</a>
    <a href="#clients"><svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M17 21v-2a4 4 0 0 0-4-4H5a4 4 0 0 0-4 4v2"/><circle cx="9" cy="7" r="4"/><path d="M23 21v-2a4 4 0 0 0-3-3.87"/><path d="M16 3.13a4 4 0 0 1 0 7.75"/></svg>连接管理</a>
    <a href="#network"><svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><rect x="1" y="5" width="22" height="14" rx="2"/><path d="M7 9h2m4 0h4M7 13h2m4 0h4"/></svg>网络接口</a>
    <a href="#logs"><svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M3 12h4l3-8 4 16 3-8h4"/></svg>运行日志</a>
    <a href="#client"><svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><rect x="2" y="3" width="20" height="14" rx="2"/><path d="M8 21h8M12 17v4"/></svg>电脑客户端</a>
    <a href="#about"><svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><circle cx="12" cy="12" r="9"/><path d="M12 16v-4"/><path d="M12 8h.01"/></svg>关于</a>
  </nav>
</aside>

<main class="main">
<div class="content">
<section class="sec active" id="overview">
<div class="ov-head">
  <div>
    <h1>概览</h1>
    <p>采集服务运行状态与系统信息</p>
  </div>
  <button id="refreshBtn" class="refresh" type="button">
    <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M21 12a9 9 0 1 1-2.6-6.4"/><path d="M21 3v6h-6"/></svg>
    刷新
  </button>
</div>

<div class="ov-hero" id="ovHero">
  <div class="ok"><svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round"><circle cx="12" cy="12" r="9"/><path d="m8.5 12 2.4 2.4 4.6-4.8"/></svg></div>
  <div class="txt">
    <h2 id="ovStatusTitle">服务运行中</h2>
    <div class="sub" id="ovStatusSub">采集服务正常，系统状态良好</div>
  </div>
  <div class="nums">
    <div class="num"><div class="k">已运行</div><div class="v" id="stUp">—</div></div>
    <div class="num"><div class="k">在线电脑</div><div class="v"><span id="stOnline">—</span><small>台</small></div></div>
    <div class="num"><div class="k">服务端口</div><div class="v" id="stPort">—</div></div>
  </div>
</div>

<div class="ov-grid">
  <div class="ov-card">
    <header>
      <h3>系统信息</h3>
      <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><rect x="2" y="3" width="20" height="14" rx="2"/><path d="M8 21h8M12 17v4"/></svg>
    </header>
    <div class="ov-row">
      <span class="k"><svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M20.6 13.4 12 22l-9-9V4a1 1 0 0 1 1-1h9z"/><circle cx="7.5" cy="7.5" r="1.5"/></svg>主机名</span>
      <span class="v host-name"><span id="stHost">—</span><button id="copyHost" class="copy-mini" type="button" title="复制主机名"><svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><rect x="9" y="9" width="11" height="11" rx="2"/><path d="M5 15V5a1 1 0 0 1 1-1h10"/></svg></button></span>
    </div>
    <div class="ov-row">
      <span class="k"><svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><circle cx="12" cy="12" r="9"/><path d="M12 11v5M12 8h.01"/></svg>版本</span>
      <span class="v" id="stVer">—</span>
    </div>
    <div class="ov-row">
      <span class="k"><svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><rect x="2" y="4" width="20" height="12" rx="2"/><path d="M6 20h12"/></svg>服务端口</span>
      <span class="v" id="stPortSys">—</span>
    </div>
    <div class="ov-note">以上信息来自当前 NAS 设备，配对时请核对主机名与端口。</div>
  </div>

  <div class="ov-card">
    <header>
      <h3>采集状态</h3>
      <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><circle cx="12" cy="12" r="9"/><path d="M12 11v5M12 8h.01"/></svg>
    </header>
    <div class="gpu-box">
      <span class="tag">GPU</span>
      <span class="t">显卡采集</span>
      <span class="s" id="ovGpu">—</span>
    </div>
    <div class="ov-row"><span class="k">采集服务</span><span class="v" id="ovSvc">—</span></div>
    <div class="ov-row"><span class="k">数据同步</span><span class="v" id="ovSync">—</span></div>
    <div class="ov-row"><span class="k">CPU 占用</span><span class="v" id="ovCpu">—</span></div>
    <div class="ov-row"><span class="k">内存占用</span><span class="v" id="ovMem">—</span></div>
    <div class="ov-note">采集服务与显卡状态实时更新，异常时请查看运行日志。</div>
  </div>

  <div class="ov-card">
    <header>
      <h3>连接概览</h3>
      <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><rect x="2" y="3" width="20" height="14" rx="2"/><path d="M8 21h8M12 17v4"/></svg>
    </header>
    <div class="ov-big"><span id="ovOnline">0</span><small>台电脑在线</small></div>
    <div class="ov-row">
      <span class="k"><span class="mini-dot" id="ovClientDot"></span><span id="ovClientName">电脑客户端</span></span>
      <span class="v ok" id="ovClientState">在线</span>
    </div>
    <div class="ov-note">在线电脑数量实时更新。若客户端连接异常，请到「连接管理」查看。</div>
  </div>
</div>

<div class="ov-foot">核桃胶囊 NAS · 采集服务状态一览</div>
</section>

<section class="sec" id="client">
<div class="ov-head"><div><h1>电脑客户端</h1><p>下载并安装 Windows 客户端，连接本 NAS 查看状态</p></div></div>
<section class="cli-card">
  <div class="cli-head"><div class="ic"><svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M12 3v12m0 0l-4-4m4 4l4-4"/><path d="M4 17v2a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2v-2"/></svg></div><h3>电脑客户端</h3></div>
  <p class="cli-desc">在 Windows 电脑上安装「核桃胶囊」客户端，填入本页的配对令牌即可实时查看 NAS 状态。本次安装需要到官网下载客户端，之后可直接在客户端「关于」页联网检查更新。</p>
  <div class="cli-box">
    <div class="t"><b>Windows 版</b><span>本次安装请前往官网下载页</span></div>
    <a id="dlBtn" class="btn-dark" href="https://hetao.mzl.cc/download" target="_blank" rel="noopener noreferrer">前往官网下载</a>
  </div>
</section>
<div class="cli-warn">
  <div class="h"><svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M10.29 3.86 1.82 18a2 2 0 0 0 1.71 3h16.94a2 2 0 0 0 1.71-3L13.71 3.86a2 2 0 0 0-3.42 0z"/><path d="M12 9v4m0 4h.01"/></svg><span>安装与更新提示</span></div>
  <ul>
    <li><b>未签名的常规提示</b>：安装包是未做代码签名的 .exe，浏览器或 Windows 可能提示“此文件不常见”或“已保护你的电脑”。这是未签名的常规提示，并非病毒。</li>
    <li><b>安全说明</b>：监控数据只与局域网内的本台 NAS 通信，不上传监控数据、不监听公网端口；联网仅用于检查客户端版本更新，可放心安装。</li>
    <li><b>后续更新</b>：在客户端「关于」页点“检查更新”即可，无需回到本页重新下载。</li>
    <li><b>若被拦截</b>：浏览器里点“保留”；Windows 提示里点“更多信息 → 仍要运行”。</li>
  </ul>
</div>
</section>

<section class="sec" id="about">
<div class="ov-head"><div><h1>关于</h1></div></div>
<section class="ab-hero">
  <div class="ab-icon"><img src="api/icon" alt="核桃胶囊" onerror="this.style.display='none';this.parentNode.textContent='核'"></div>
  <div class="ab-body">
    <div class="ab-name"><h2>核桃胶囊</h2><span class="ab-ver" id="aboutVer">v—</span></div>
    <div class="ab-meta">
      <span>作者：蓝胖纸</span>
    </div>
  </div>
  <span class="ab-side">NAS 端</span>
</section>
<div class="ab-grid">
  <div class="ab-card">
    <div class="ab-lbl"><svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M4 19.5A2.5 2.5 0 0 1 6.5 17H20"/><path d="M6.5 2H20v20H6.5A2.5 2.5 0 0 1 4 19.5v-15A2.5 2.5 0 0 1 6.5 2z"/></svg>博客</div>
    <div class="ab-row"><span class="ab-flex"><a class="ab-link-teal" href="https://blog.mzl.cc/" target="_blank" rel="noopener noreferrer">https://blog.mzl.cc/</a></span><a class="ab-btn" href="https://blog.mzl.cc/" target="_blank" rel="noopener noreferrer" title="打开博客"><svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M14 4h6v6"/><path d="M20 4 10 14"/><path d="M20 14v4a2 2 0 0 1-2 2H6a2 2 0 0 1-2-2V6a2 2 0 0 1 2-2h4"/></svg></a></div>
  </div>
  <div class="ab-card">
    <div class="ab-lbl"><svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><rect x="3" y="4" width="18" height="16" rx="2"/><path d="M3 9h18"/><path d="M9 9v11"/></svg>产品定位</div>
    <div class="ab-val">让 NAS 状态一目了然</div>
  </div>
  <div class="ab-card">
    <div class="ab-lbl"><svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><circle cx="12" cy="12" r="9"/><path d="M3 12h18"/><path d="M12 3a15 15 0 0 1 0 18 15 15 0 0 1 0-18z"/></svg>官方网站</div>
    <div class="ab-row"><span class="ab-flex"><a class="ab-link-teal" href="https://hetao.mzl.cc/" target="_blank" rel="noopener noreferrer">https://hetao.mzl.cc/</a></span><a class="ab-btn" href="https://hetao.mzl.cc/" target="_blank" rel="noopener noreferrer" title="打开官网"><svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M14 4h6v6"/><path d="M20 4 10 14"/><path d="M20 14v4a2 2 0 0 1-2 2H6a2 2 0 0 1-2-2V6a2 2 0 0 1 2-2h4"/></svg></a></div>
  </div>
  <div class="ab-card">
    <div class="ab-lbl"><svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M21 11.5a8.4 8.4 0 0 1-9 8.4 9 9 0 0 1-4-.9L3 21l1.9-4.6A8.4 8.4 0 0 1 12 3a8.4 8.4 0 0 1 9 8.5z"/></svg>问题反馈</div>
    <div class="ab-row"><span class="ab-val ab-flex">QQ 群 2153084440</span><button class="ab-btn" id="qqCopyBtn" type="button" title="复制群号"><svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><rect x="9" y="9" width="11" height="11" rx="2"/><path d="M5 15V5a2 2 0 0 1 2-2h10"/></svg></button></div>
  </div>
</div>
</section>

<section class="sec" id="clients">
<div class="ov-head"><div><h1>连接管理</h1><p>查看并管理当前连接到本 NAS 的电脑客户端</p></div>
<button id="clientRefresh" class="refresh"><svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M23 4v6h-6M1 20v-6h6"/><path d="M3.51 9a9 9 0 0 1 14.85-3.36L23 10M1 14l4.64 4.36A9 9 0 0 0 20.49 15"/></svg>刷新</button></div>
<div class="cl-stats">
  <div class="cl-stat"><div class="ic green"><svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M17 21v-2a4 4 0 0 0-4-4H5a4 4 0 0 0-4 4v2"/><circle cx="9" cy="7" r="4"/><path d="M23 21v-2a4 4 0 0 0-3-3.87"/><path d="M16 3.13a4 4 0 0 1 0 7.75"/></svg></div><div><div class="k">在线客户端</div><div class="v"><span id="clCount">—</span><small>台</small></div></div></div>
  <div class="cl-stat"><div class="ic blue"><svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><circle cx="12" cy="12" r="10"/><path d="M12 6v6l4 2"/></svg></div><div><div class="k">最长连接时长</div><div class="v" id="clLongest">—</div></div></div>
  <div class="cl-stat"><div class="ic orange"><svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M10 13a5 5 0 0 0 7.54.54l3-3a5 5 0 0 0-7.07-7.07l-1.72 1.71"/><path d="M14 11a5 5 0 0 0-7.54-.54l-3 3a5 5 0 0 0 7.07 7.07l1.71-1.71"/></svg></div><div><div class="k">订阅模式</div><div class="v" id="clDetail">—</div></div></div>
</div>
<section class="card">
<div class="cl-card-head"><h3>在线客户端</h3><svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><circle cx="12" cy="12" r="10"/><path d="M12 16v-4m0-4h.01"/></svg></div>
<p class="hint">当前连接到本 NAS 的电脑端。可临时断开某条连接（客户端会自动重连），或按 IP 禁用某台电脑——禁用后该电脑将无法连接，直到在这里解除；解除后需重启该电脑上的客户端才会重新连接。</p>
<table class="tbl">
<thead><tr><th>设备</th><th>IP</th><th>版本</th><th>已连接</th><th>订阅</th><th class="act">操作</th></tr></thead>
<tbody id="clientBody"><tr><td colspan="6" class="empty">加载中…</td></tr></tbody>
</table>
<div id="blockedWrap" style="display:none">
<h2 style="margin-top:18px;font-size:14px"><svg class="ic" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><circle cx="12" cy="12" r="10"/><path d="m4.9 4.9 14.2 14.2"/></svg>已禁用的电脑</h2>
<div class="blocked" id="blockedList"></div>
</div>
</section>
</section>

<section class="sec" id="network">
<div class="ov-head"><div><h1>网络接口</h1><p>配置用于统计网络速率的物理网卡与协商速率</p></div></div>
<div class="ne-stats">
  <div class="ne-stat"><div class="ic"><svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><rect x="1" y="5" width="22" height="14" rx="2"/><path d="M7 9h2m4 0h4M7 13h2m4 0h4"/></svg></div><div><div class="k">当前生效网卡</div><div class="v" id="ifaceEff">—</div></div></div>
  <div class="ne-stat"><div class="ic"><svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M12 14l4-4"/><path d="M3.34 19a10 10 0 1 1 17.32 0"/></svg></div><div><div class="k">当前生效速率</div><div class="v" id="speedNote">—</div></div></div>
</div>
<div class="ne-grid">
  <section class="ne-card">
    <div class="ne-head"><span class="ne-num">1</span><h3>统计网卡</h3></div>
    <p class="hint">选择用于统计速率的物理网卡。选「自动」则由系统按默认路由挑选。</p>
    <label class="ne-label" for="ifaceSel">物理网卡</label>
    <div class="ne-row">
      <div class="ne-field"><select id="ifaceSel"></select></div>
      <button id="saveIface" class="ne-save">保存</button>
    </div>
    <p class="ne-note"><svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><circle cx="12" cy="12" r="10"/><path d="M12 16v-4m0-4h.01"/></svg><span>网卡变更后，网络速率统计将从新选中的网卡读取。</span></p>
  </section>
  <section class="ne-card">
    <div class="ne-head"><span class="ne-num">2</span><h3>网卡协商速率</h3></div>
    <p class="hint">用于计算网络环百分比。WiFi 网卡无法自动读取，可手动填写。</p>
    <label class="ne-label" for="speedInp">协商速率</label>
    <div class="ne-row">
      <div class="ne-field">
        <input id="speedInp" type="number" min="0" max="400000" step="1" placeholder="0" list="speedOpts">
        <span class="unit">Mbps</span>
      </div>
      <datalist id="speedOpts">
        <option value="100"></option>
        <option value="1000"></option>
        <option value="2500"></option>
        <option value="10000"></option>
        <option value="433"></option>
        <option value="866"></option>
        <option value="1200"></option>
        <option value="2400"></option>
      </datalist>
      <button id="saveSpeed" class="ne-save">保存速率</button>
    </div>
    <p class="ne-note"><svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><circle cx="12" cy="12" r="10"/><path d="M12 16v-4m0-4h.01"/></svg><span>填写值应与网卡实际协商速率一致，以保证统计准确。</span></p>
  </section>
</div>
</section>

<section class="sec" id="security">
<div class="ov-head"><div><h1>令牌与安全</h1><p>在电脑客户端的设置中填入本令牌，即可连接查看监控数据。</p></div></div>
<section class="card tok-main">
  <div class="tok-card-head">
    <div class="ic"><svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M21 2l-2 2m-7.61 7.61a5.5 5.5 0 1 1-7.778 7.778 5.5 5.5 0 0 1 7.777-7.777zm0 0L15.5 7.5m0 0l3 3L22 7l-3-3m-3.5 3.5L19 4"/></svg></div>
    <div><h2>配对令牌</h2><p>仅管理员可查看完整令牌</p></div>
  </div>
  <div class="token-row">
    <div class="tok-field">
      <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><rect x="3" y="11" width="18" height="11" rx="2"/><path d="M7 11V7a5 5 0 0 1 10 0v4"/></svg>
      <code id="tokenText">—</code>
    </div>
    <button id="showBtn" class="tok-show">显示</button>
    <button id="copyBtn" class="tok-copy">复制</button>
  </div>
  <p class="tok-note"><svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><circle cx="12" cy="12" r="10"/><path d="M12 16v-4m0-4h.01"/></svg><span>令牌默认打码，点「显示 / 复制」需当前用户为管理员。复制后粘贴到电脑客户端「设置 NAS 连接」的配对令牌一栏。</span></p>
</section>
<section class="card ext-card" style="margin-top:14px">
  <div class="ext-head">
    <div class="ext-title">
      <span class="ic"><svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><circle cx="12" cy="12" r="10"/><path d="M2 12h20"/><path d="M12 2a15.3 15.3 0 0 1 4 10 15.3 15.3 0 0 1-4 10 15.3 15.3 0 0 1-4-10 15.3 15.3 0 0 1 4-10z"/></svg></span>
      <h2>公网连接</h2>
    </div>
    <span id="externalBadge" class="ext-badge off">已关闭</span>
  </div>
  <div class="ext-body">
    <div class="ext-info">
      <label for="allowExternal">允许公网连接</label>
      <p class="ext-desc">关闭后公网无法访问，局域网直连仍可用。</p>
    </div>
    <label class="switch" aria-label="允许公网连接">
      <input id="allowExternal" type="checkbox">
      <span class="track"><span class="thumb"></span></span>
    </label>
  </div>
  <div id="externalMsg" class="ext-status off">正在读取公网连接设置…</div>
  <p class="ext-help">电脑端在「设置 › 连接」填写 FN ID 和配对令牌，并完成 NAS 账号授权即可公网连接。</p>
</section>
<div class="tok-grid">
  <section class="tok-panel">
    <header><h3>如何使用令牌</h3><svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><circle cx="12" cy="12" r="10"/><path d="M12 16v-4m0-4h.01"/></svg></header>
    <div class="tok-steps">
      <div class="tok-step"><span class="n">1</span><span>点击 <b>复制</b> 获取当前配对令牌</span></div>
      <div class="tok-step"><span class="n">2</span><span>打开电脑客户端，进入 <b>设置 NAS 连接</b></span></div>
      <div class="tok-step"><span class="n">3</span><span>粘贴到 <b>配对令牌</b> 一栏并保存即可连接</span></div>
    </div>
  </section>
  <section class="tok-panel">
    <header><h3>安全提示</h3><svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M12 2 3 6v6c0 5 3.8 8.7 9 10 5.2-1.3 9-5 9-10V6z"/><path d="M12 8v4m0 3h.01"/></svg></header>
    <div class="tok-checks">
      <div class="tok-check"><svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round"><path d="M20 6L9 17l-5-5"/></svg><span>令牌默认打码，防止他人窥视</span></div>
      <div class="tok-check"><svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round"><path d="M20 6L9 17l-5-5"/></svg><span>显示与复制操作需要管理员权限</span></div>
      <div class="tok-check"><svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round"><path d="M20 6L9 17l-5-5"/></svg><span>请妥善保管，避免泄露给他人</span></div>
    </div>
  </section>
</div>
<section class="tok-reset">
  <div class="ic"><svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M10.29 3.86 1.82 18a2 2 0 0 0 1.71 3h16.94a2 2 0 0 0 1.71-3L13.71 3.86a2 2 0 0 0-3.42 0z"/><path d="M12 9v4m0 4h.01"/></svg></div>
  <div class="txt"><h3>重置令牌</h3><p>重置后旧令牌立即失效，所有客户端需用新令牌重新配对。</p></div>
  <button id="resetBtn" class="danger">重置令牌</button>
</section>
</section>

<section class="sec" id="logs">
<div class="ov-head"><div><h1>运行日志</h1><p>查看采集服务的运行记录，排查连接与采集问题</p></div>
<button id="logBtn" class="refresh green"><svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M23 4v6h-6M1 20v-6h6"/><path d="M3.51 9a9 9 0 0 1 14.85-3.36L23 10M1 14l4.64 4.36A9 9 0 0 0 20.49 15"/></svg>刷新日志</button></div>
<section class="card">
<div class="log-head">
  <div class="t"><svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M3 12h4l3-8 4 16 3-8h4"/></svg><h3>日志输出</h3></div>
  <div class="log-state" id="logStatus">等待加载</div>
</div>
<div class="log-panel">
  <pre id="logText"></pre>
  <div class="log-empty" id="logEmpty">
    <div class="ic"><svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M14 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V8z"/><path d="M14 2v6h6M9 15h6"/></svg></div>
    <h4>暂无日志</h4>
    <p>点击右上角「刷新日志」加载运行日志</p>
    <button id="logEmptyBtn" class="log-refresh">刷新日志</button>
  </div>
</div>
</section>
</section>
</div>
</main>
</div>
<div class="toast" id="toast"></div>
<script>
var BASE = location.pathname.replace(/\/+$/, '');
function api(p){ return BASE + p; }
function toast(msg){
  var t = document.getElementById('toast');
  t.textContent = msg; t.className = 'toast show';
  setTimeout(function(){ t.className = 'toast'; }, 1600);
}
function fmtDur(s){
  s = s | 0;
  var d = Math.floor(s/86400), h = Math.floor(s%86400/3600), m = Math.floor(s%3600/60);
  if (d > 0) return d + '天' + h + '小时';
  if (h > 0) return h + '小时' + m + '分';
  if (m > 0) return m + '分';
  return s + '秒';
}
function fmtBytes(n){
  if (!n) return '';
  if (n >= 1048576) return (n/1048576).toFixed(1) + ' MB';
  if (n >= 1024) return (n/1024).toFixed(0) + ' KB';
  return n + ' B';
}
// 令牌默认只显示打码值；完整值由管理员点“显示/复制”时向 /api/token 获取。
var tokenPlain = '';
var tokenMasked = '';
var tokenShown = false;
// 当前生效网卡名（协商速率按此网卡保存）
var effIface = '';
function setShowBtn(shown){
  var b = document.getElementById('showBtn');
  if (b) b.textContent = shown ? '隐藏' : '显示';
}
function setTokenMasked(m){
  tokenPlain = '';
  tokenMasked = m || '';
  tokenShown = false;
  document.getElementById('tokenText').textContent = m || '—';
  setShowBtn(false);
}
function setTokenPlain(t){
  tokenPlain = t || '';
  tokenShown = !!tokenPlain;
  document.getElementById('tokenText').textContent = tokenPlain || '—';
  setShowBtn(tokenShown);
}
function ensureTokenPlain(){
  if (tokenPlain) return Promise.resolve(tokenPlain);
  return fetch(api('/api/token')).then(function(r){ if (!r.ok) throw 0; return r.json(); })
    .then(function(o){ setTokenPlain(o.token); return tokenPlain; });
}
document.getElementById('showBtn').onclick = function(){
  if (tokenShown) {
    setTokenMasked(tokenMasked);
    toast('已隐藏');
    return;
  }
  ensureTokenPlain().then(function(){ toast('已显示'); }, function(){ toast('需要管理员权限'); });
};
function loadState(silent){
  fetch(api('/api/state')).then(function(r){ return r.json(); }).then(function(s){
    document.getElementById('stHost').textContent = s.hostname || '—';
    document.getElementById('stVer').textContent = s.version || '—';
    var abVer = 'v' + (s.version || '—');
    document.getElementById('aboutVer').textContent = abVer;
    document.getElementById('stUp').textContent = fmtDur(s.uptime_sec || 0);
    document.getElementById('stPort').textContent = s.service_port || '—';
    document.getElementById('stPortSys').textContent = s.service_port || '—';
    var online = s.clients_online || 0;
    document.getElementById('stOnline').textContent = online;
    document.getElementById('ovOnline').textContent = online;
    var gpu = s.gpu_status || '—';
    var gpuEl = document.getElementById('ovGpu');
    if (s.collector_sleeping && gpu === '检测中') gpu = '—';
    gpuEl.textContent = gpu;
    gpuEl.className = 's' + ((gpu === '正常' || gpu === '部分可用' || gpu === '—') ? '' : ' bad');
    setServiceState(true, s);
    loadOverviewClients();
    if (!tokenPlain) setTokenMasked(s.token_masked);
    document.getElementById('ifaceEff').textContent = s.iface_effective || '未知';
    document.getElementById('speedNote').textContent = (s.iface_effective && s.speed_effective) ? (s.speed_effective + ' Mbps') : '未知';
    if (silent) return; // 后台轮询只刷新状态，不改动用户正在编辑的设置项
    var sel = document.getElementById('ifaceSel');
    sel.innerHTML = '';
    var optAuto = document.createElement('option');
    optAuto.value = ''; optAuto.textContent = '自动（按默认路由）';
    sel.appendChild(optAuto);
    (s.ifaces || []).forEach(function(n){
      var o = document.createElement('option');
      o.value = n; o.textContent = n;
      sel.appendChild(o);
    });
    sel.value = s.iface || '';
    // 协商速率：手动值按网卡存；WiFi 网卡读不到时由用户填写
    effIface = s.iface_effective || '';
    var speeds = s.net_speeds || {};
    document.getElementById('speedInp').value = (effIface && speeds[effIface]) ? speeds[effIface] : '';
  }).catch(function(){ setServiceState(false); if (!silent) toast('加载状态失败'); });
}
// 服务状态以采集器真实运行情况为准：运行且有新鲜采样，或无连接处于空闲休眠，都算正常
function setServiceState(apiOk, s){
  var running = !!(apiOk && s && s.collector_running);
  var sleeping = !!(apiOk && s && s.collector_sleeping);
  var age = (s && typeof s.last_sample_sec === 'number') ? s.last_sample_sec : -1;
  var fresh = running && age >= 0 && age <= 5;
  var ok = sleeping || (running && fresh);
  document.getElementById('ovHero').classList.toggle('err', !ok);
  document.getElementById('ovStatusTitle').textContent = sleeping ? '空闲休眠中' : (ok ? '服务运行中' : '服务运行异常');
  document.getElementById('ovStatusSub').textContent = sleeping ? '当前无连接，已暂停采集以节省资源，有连接后自动恢复'
    : (ok ? '采集服务正常，系统状态良好'
      : (!apiOk ? '无法连接采集服务，请稍后刷新'
        : (!running ? '采集循环未启动，请查看运行日志'
          : '采集数据未更新，请查看运行日志')));
  var svc = document.getElementById('ovSvc');
  svc.textContent = sleeping ? '休眠中' : (running ? '已启动' : '未启动');
  svc.className = 'v ' + ((sleeping || running) ? 'ok' : 'bad');
  var sync = document.getElementById('ovSync');
  sync.textContent = sleeping ? '已暂停' : (fresh ? '正常' : (age < 0 ? '等待首采' : '数据延迟'));
  sync.className = 'v ' + ((sleeping || fresh) ? 'ok' : 'bad');
}
// 连接概览：显示在线电脑的设备名（取第一条，多台时附数量）
function loadOverviewClients(){
  fetch(api('/api/clients')).then(function(r){ if (!r.ok) throw 0; return r.json(); }).then(function(o){
    var active = o.active || [];
    var el = document.getElementById('ovClientName');
    var st = document.getElementById('ovClientState');
    var dot = document.getElementById('ovClientDot');
    if (!active.length) {
      el.textContent = '暂无在线电脑';
      st.textContent = '离线';
      st.className = 'v';
      dot.className = 'mini-dot off';
      return;
    }
    var name = active[0].device || '未知设备';
    if (active.length > 1) name += ' 等 ' + active.length + ' 台';
    el.textContent = name;
    st.textContent = '在线';
    st.className = 'v ok';
    dot.className = 'mini-dot';
  }).catch(function(){
    document.getElementById('ovClientName').textContent = '电脑客户端';
    var st = document.getElementById('ovClientState');
    st.textContent = '未知';
    st.className = 'v';
    document.getElementById('ovClientDot').className = 'mini-dot off';
  });
}
// 本应用进程的 CPU / 内存用量（概览「采集状态」卡）
function loadUsage(){
  fetch(api('/api/usage')).then(function(r){ return r.json(); }).then(function(u){
    document.getElementById('ovCpu').textContent = (typeof u.cpu_percent === 'number') ? (u.cpu_percent.toFixed(1) + '%') : '—';
    document.getElementById('ovMem').textContent = u.mem_bytes ? fmtBytes(u.mem_bytes) : '—';
  }).catch(function(){
    document.getElementById('ovCpu').textContent = '—';
    document.getElementById('ovMem').textContent = '—';
  });
}
document.getElementById('copyBtn').onclick = function(){
  ensureTokenPlain().then(function(tok){
    if (navigator.clipboard) {
      return navigator.clipboard.writeText(tok).then(function(){ toast('已复制'); }, function(){ toast('复制失败，请手动选择'); });
    }
    var r = document.createRange(); r.selectNodeContents(document.getElementById('tokenText'));
    var sel = getSelection(); sel.removeAllRanges(); sel.addRange(r);
    try { document.execCommand('copy'); toast('已复制'); } catch(e){ toast('请手动复制'); }
  }).catch(function(){ toast('需要管理员权限'); });
};
function copyText(text){
  if (navigator.clipboard) {
    return navigator.clipboard.writeText(text).then(function(){ toast('已复制'); }, function(){ toast('复制失败，请手动选择'); });
  }
  var ta = document.createElement('textarea');
  ta.value = text; ta.style.position = 'fixed'; ta.style.opacity = '0';
  document.body.appendChild(ta); ta.select();
  try { document.execCommand('copy'); toast('已复制'); } catch(e){ toast('复制失败，请手动选择'); }
  document.body.removeChild(ta);
}
document.getElementById('refreshBtn').onclick = function(){
  loadState();
  loadUsage();
  if (curSec === 'clients') loadClients();
  toast('已刷新');
};
document.getElementById('copyHost').onclick = function(){
  var h = document.getElementById('stHost').textContent;
  if (!h || h === '—') return;
  if (navigator.clipboard) {
    navigator.clipboard.writeText(h).then(function(){ toast('已复制主机名'); }, function(){ toast('复制失败'); });
  } else {
    toast('请手动选择主机名');
  }
};
document.getElementById('saveIface').onclick = function(){
  var name = document.getElementById('ifaceSel').value;
  fetch(api('/api/iface'), {method:'POST', headers:{'Content-Type':'application/json','X-Capsule-Csrf':'1'}, body: JSON.stringify({name:name})})
    .then(function(r){ if(!r.ok) throw 0; return r.json(); })
    .then(function(){ toast('已保存'); loadState(); })
    .catch(function(){ toast('保存失败（需要管理员权限）'); });
};
document.getElementById('saveSpeed').onclick = function(){
  if (!effIface) { toast('未识别到生效网卡'); return; }
  var v = document.getElementById('speedInp').value;
  var mbps = (v === '') ? 0 : parseInt(v, 10);
  if (isNaN(mbps) || mbps < 0) { toast('请输入有效速率（0＝自动识别）'); return; }
  fetch(api('/api/netspeed'), {method:'POST', headers:{'Content-Type':'application/json','X-Capsule-Csrf':'1'}, body: JSON.stringify({name:effIface, mbps:mbps})})
    .then(function(r){ if(!r.ok) throw 0; return r.json(); })
    .then(function(){ toast('已保存'); loadState(); })
    .catch(function(){ toast('保存失败（需要管理员权限）'); });
};
document.getElementById('resetBtn').onclick = function(){
  if (!confirm('确定重置配对令牌？所有客户端需用新令牌重新配对。')) return;
  fetch(api('/api/token/reset'), {method:'POST', headers:{'Content-Type':'application/json','X-Capsule-Csrf':'1'}, body:'{}'})
    .then(function(r){ if(!r.ok) throw 0; return r.json(); })
    .then(function(s){ setTokenPlain(s.token); toast('已重置，请更新客户端'); })
    .catch(function(){ toast('重置失败（需要管理员权限）'); });
};
function loadLogs(){
  var st = document.getElementById('logStatus');
  st.className = 'log-state';
  st.textContent = '加载中…';
  fetch(api('/api/logs?lines=300')).then(function(r){ return r.text(); }).then(function(t){
    var has = !!t.replace(/\s/g, '');
    var pre = document.getElementById('logText');
    pre.textContent = t;
    pre.style.display = has ? 'block' : 'none';
    document.getElementById('logEmpty').style.display = has ? 'none' : 'flex';
    st.className = 'log-state' + (has ? ' ok' : '');
    st.textContent = has ? '已加载' : '暂无日志';
  }).catch(function(){
    st.className = 'log-state bad';
    st.textContent = '加载失败';
    toast('读取日志失败');
  });
}
document.getElementById('logBtn').onclick = loadLogs;
document.getElementById('logEmptyBtn').onclick = loadLogs;
// 关于：复制 QQ 群号（非安全上下文回退到 execCommand）
document.getElementById('qqCopyBtn').onclick = function(){
  var qq = '2153084440';
  function ok(){ toast('已复制群号 ' + qq); }
  function fallback(){
    var ta = document.createElement('textarea');
    ta.value = qq;
    ta.style.position = 'fixed';
    ta.style.opacity = '0';
    document.body.appendChild(ta);
    ta.select();
    try {
      if (document.execCommand('copy')) ok();
      else toast('复制失败，请手动选择群号');
    } finally { document.body.removeChild(ta); }
  }
  if (navigator.clipboard && navigator.clipboard.writeText) {
    navigator.clipboard.writeText(qq).then(ok, fallback);
  } else {
    fallback();
  }
};
// 左侧菜单：分区切换（页面本身不纵向滚动，只有内容区内部滚动）
var secEls = [].slice.call(document.querySelectorAll('section.sec'));
var menuLinks = [].slice.call(document.querySelectorAll('#menu a'));
var curSec = '';
function showSec(id){
  var found = false;
  secEls.forEach(function(s){
    if (s.id === id) found = true;
  });
  if (!found) id = 'overview';
  curSec = id;
  secEls.forEach(function(s){ s.classList.toggle('active', s.id === id); });
  menuLinks.forEach(function(a){ a.classList.toggle('active', a.getAttribute('href') === '#' + id); });
  // 手机版顶部菜单可横向滚动：切换分区后把当前菜单项滚进可视区
  var menu = document.getElementById('menu');
  var actLink = menu && menu.querySelector('a.active');
  if (menu && actLink && window.matchMedia('(max-width:900px)').matches) {
    var mr = menu.getBoundingClientRect();
    var ar = actLink.getBoundingClientRect();
    if (ar.left < mr.left) menu.scrollLeft -= (mr.left - ar.left + 8);
    else if (ar.right > mr.right) menu.scrollLeft += (ar.right - mr.right + 8);
  }
  var main = document.querySelector('.main');
  if (main) main.scrollTop = 0;
  if (location.hash !== '#' + id) history.replaceState(null, '', '#' + id);
  if (id === 'clients') loadClients();
}
menuLinks.forEach(function(a){
  a.addEventListener('click', function(e){
    e.preventDefault();
    showSec(a.getAttribute('href').slice(1));
  });
});
window.addEventListener('hashchange', function(){ showSec(location.hash.slice(1)); });
// 手机版：左右滑动切换分区（左滑下一页、右滑上一页），与顶部菜单 / 地址栏 hash 同步
(function(){
  if (window.__bridgeMode) return;
  var mq = window.matchMedia('(max-width:900px)');
  var ids = menuLinks.map(function(a){ return a.getAttribute('href').slice(1); });
  var sx = 0, sy = 0, tracking = false;
  function go(delta){
    var cur = ids.indexOf(curSec);
    if (cur < 0) cur = 0;
    var next = cur + delta;
    if (next < 0 || next >= ids.length) return;
    showSec(ids[next]);
  }
  document.addEventListener('touchstart', function(e){
    if (!mq.matches || e.touches.length !== 1) { tracking = false; return; }
    var t = e.target;
    // 菜单条本身、可点击控件、代码块、表格内不触发滑动切换，避免与点击/滚动冲突
    if (t && t.closest && t.closest('#menu, a, button, input, textarea, select, pre, code, .tbl')) {
      tracking = false;
      return;
    }
    sx = e.touches[0].clientX;
    sy = e.touches[0].clientY;
    tracking = true;
  }, {passive: true});
  document.addEventListener('touchend', function(e){
    if (!tracking) return;
    tracking = false;
    if (!mq.matches || !e.changedTouches || !e.changedTouches.length) return;
    var dx = e.changedTouches[0].clientX - sx;
    var dy = e.changedTouches[0].clientY - sy;
    // 横向位移足够大且明显大于纵向位移，才判定为翻页手势
    if (Math.abs(dx) < 60 || Math.abs(dx) < Math.abs(dy) * 1.6) return;
    go(dx < 0 ? 1 : -1);
  }, {passive: true});
})();

// 连接管理：在线电脑端列表与断开/禁用操作
function esc(s){
  return String(s == null ? '' : s).replace(/[&<>"']/g, function(c){
    return {'&':'&amp;','<':'&lt;','>':'&gt;','"':'&quot;',"'":'&#39;'}[c];
  });
}
function fmtAgo(sec){
  sec = sec | 0;
  if (sec < 60) return sec + ' 秒';
  if (sec < 3600) return Math.floor(sec / 60) + ' 分钟';
  if (sec < 86400) return Math.floor(sec / 3600) + ' 小时';
  return Math.floor(sec / 86400) + ' 天';
}
function loadClients(){
  fetch(api('/api/clients')).then(function(r){ if (!r.ok) throw 0; return r.json(); }).then(function(o){
    var active = o.active || [];
    var body = document.getElementById('clientBody');
    var longest = 0;
    active.forEach(function(c){ if ((c.connected_sec | 0) > longest) longest = c.connected_sec | 0; });
    document.getElementById('clCount').textContent = active.length;
    document.getElementById('clLongest').textContent = active.length ? fmtAgo(longest) : '—';
    document.getElementById('clDetail').textContent = active.length ? (active[0].detail || '—') : '—';
    var devIcon = '<span class="ic"><svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><rect x="2" y="3" width="20" height="14" rx="2"/><path d="M8 21h8M12 17v4"/></svg></span>';
    if (!active.length) {
      body.innerHTML = '<tr><td colspan="6" class="empty">当前没有电脑端连接。在 Windows 客户端填入配对令牌后，这里会显示在线设备。</td></tr>';
    } else {
      body.innerHTML = active.map(function(c){
        var dev = c.device ? esc(c.device) : '未知设备';
        var sub = c.device ? '电脑客户端' : '旧版客户端（未上报设备名）';
        return '<tr>'
          + '<td data-label="设备" class="value"><div class="dev-cell">' + devIcon
          + '<div><span class="dev">' + dev + '</span><span class="sub">' + sub + '</span></div></div></td>'
          + '<td data-label="IP" class="mono value">' + esc(c.ip) + '</td>'
          + '<td data-label="版本" class="mono value">' + (c.version ? esc(c.version) : '—') + '</td>'
          + '<td data-label="已连接" class="value"><span class="pill-ok">' + fmtAgo(c.connected_sec) + '</span></td>'
          + '<td data-label="订阅" class="value">' + esc(c.detail || '—') + '</td>'
          + '<td class="actcell"><div class="act">'
          + '<button class="tiny line" data-act="kick" data-id="' + esc(c.id) + '">断开</button>'
          + '<button class="tiny danger" data-act="block" data-ip="' + esc(c.ip) + '">禁用</button>'
          + '</div></td></tr>';
      }).join('');
    }
    var blocked = o.blocked || [];
    var wrap = document.getElementById('blockedWrap');
    var list = document.getElementById('blockedList');
    wrap.style.display = blocked.length ? 'block' : 'none';
    list.innerHTML = blocked.map(function(ip){
      return '<div class="rowline"><span class="chip-ip">' + esc(ip) + '</span>'
        + '<span>已禁用，无法连接本 NAS</span>'
        + '<button class="tiny ghost" style="margin-left:auto" data-act="unblock" data-ip="' + esc(ip) + '">解除禁用</button></div>';
    }).join('');
  }).catch(function(){
    document.getElementById('clientBody').innerHTML = '<tr><td colspan="6" class="empty">加载失败（需要管理员权限）</td></tr>';
  });
}
function clientPost(path, body){
  return fetch(api(path), {method:'POST', headers:{'Content-Type':'application/json','X-Capsule-Csrf':'1'}, body: JSON.stringify(body)})
    .then(function(r){ if (!r.ok) throw 0; return r.json(); });
}
document.getElementById('clientRefresh').onclick = function(){ loadClients(); };
document.addEventListener('click', function(e){
  var b = e.target.closest ? e.target.closest('#clients button[data-act]') : null;
  if (!b) return;
  var act = b.getAttribute('data-act');
  var ip = b.getAttribute('data-ip');
  if (act === 'kick') {
    clientPost('/api/clients/kick', {id: b.getAttribute('data-id')})
      .then(function(o){ toast(o.kicked ? '已断开，客户端会自动重连' : '该连接已离线'); loadClients(); loadState(); })
      .catch(function(){ toast('操作失败（需要管理员权限）'); });
  } else if (act === 'block') {
    if (!confirm('禁用后该电脑将无法连接本 NAS，确定禁用 ' + ip + '？')) return;
    clientPost('/api/clients/block', {ip: ip, blocked: true})
      .then(function(o){ toast('已禁用 ' + o.ip); loadClients(); loadState(); })
      .catch(function(){ toast('操作失败（需要管理员权限）'); });
  } else if (act === 'unblock') {
    clientPost('/api/clients/block', {ip: ip, blocked: false})
      .then(function(o){ toast('已解除禁用 ' + o.ip); loadClients(); })
      .catch(function(){ toast('操作失败（需要管理员权限）'); });
  }
});

// 外网连接开关：局域网直连不受影响；关闭时禁止外网/网关入口访问。
(function(){
  var sw = document.getElementById('allowExternal');
  var msg = document.getElementById('externalMsg');
  var badge = document.getElementById('externalBadge');
  if (!sw) return;
  function setNote(kind, text){
    if (!msg) return;
    msg.className = 'ext-status' + (kind ? ' ' + kind : '');
    msg.textContent = text;
  }
  function setState(on){
    sw.checked = !!on;
    if (badge) {
      badge.className = 'ext-badge' + (on ? '' : ' off');
      badge.textContent = on ? '已开启' : '已关闭';
    }
    setNote(on ? '' : 'off', on ? '当前允许公网连接' : '当前未开启公网连接，仅局域网可访问');
  }
  setNote('pending', '正在读取公网连接设置…');
  fetch(api('/api/external'), {cache:'no-store'}).then(function(r){ return r.ok ? r.json() : null; }).then(function(o){
    if (o) setState(o.allow_external);
    else setNote('err', '无法读取公网连接设置（需要管理员权限）');
  }).catch(function(){ setNote('err', '无法读取公网连接设置（需要管理员权限）'); });
  sw.onchange = function(){
    var want = sw.checked;
    sw.disabled = true;
    setNote('pending', '正在保存…');
    fetch(api('/api/external'), {method:'POST', headers:{'Content-Type':'application/json','X-Capsule-Csrf':'1'}, cache:'no-store', body: JSON.stringify({allow_external: want})})
      .then(function(r){ return r.ok ? r.json() : null; })
      .then(function(o){
        sw.disabled = false;
        if (!o || !o.ok) { setState(!want); toast('保存失败（需要管理员权限）'); return; }
        setState(o.allow_external);
        toast(o.allow_external ? '已允许公网连接' : '已禁止公网连接');
      }).catch(function(){
        sw.disabled = false;
        setState(!want);
        toast('保存失败，请重试');
      });
  };
})();
// 外网浏览器确权桥接：电脑客户端打开飞牛官方登录页后回跳到本页 #hc=<端口>.<密钥>，
// 本页用浏览器自己的飞牛登录态与 NAS 同源连接，把数据帧和 HTTP 请求经本机桥转发给电脑客户端。
(function(){
  var m = /^#hc=(\d+)\.([0-9a-f]{32})$/.exec(location.hash || '');
  if (!m) return;
  window.__bridgeMode = true;
  var base = 'http://127.0.0.1:' + m[1] + '/bridge';
  var kq = '?k=' + m[2];
  // 先清掉 hash，避免后续分区路由把 #hc= 写回地址栏
  try { history.replaceState(null, '', location.pathname + location.search); } catch(e){}
  // 确权模式只展示极简卡片，不展示管理后台内容
  document.body.className = 'bridge-mode';
  var bm = document.getElementById('bridgeMode');
  var bmTxt = document.getElementById('bmText');
  var bmHint = document.getElementById('bmHint');
  bm.className = 'bm';
  var stopped = false, ws = null, fails = 0, pollFails = 0;
  function show(text, kind){
    bm.className = 'bm' + (kind ? ' ' + kind : '');
    bmTxt.textContent = text;
    if (kind === 'ok') bmHint.textContent = '可以关闭本页面了，电脑端会保持连接。';
    else if (kind === 'err') bmHint.textContent = '请回到电脑客户端重新点「测试连接」发起确权。';
    else bmHint.textContent = '请保持本页面打开，确权完成后电脑端会自动接管连接。';
  }
  function hide(){ bm.className = 'bm hide'; }
  function post(path, obj){
    return fetch(base + path + kq, {method:'POST', headers:{'Content-Type':'text/plain;charset=UTF-8'}, body: JSON.stringify(obj), cache:'no-store'});
  }
  function postState(state, msg){
    return post('/state', {state:state, msg:msg || ''}).catch(function(){});
  }
  function pushRaw(text){
    return fetch(base + '/push' + kq, {method:'POST', headers:{'Content-Type':'text/plain;charset=UTF-8'}, body: text, cache:'no-store'}).catch(function(){});
  }
  function stopBridge(text, kind){
    if (stopped) return;
    stopped = true;
    if (credRetry) { clearTimeout(credRetry); credRetry = null; }
    if (ws) { try { ws.onclose = null; ws.close(); } catch(e){} ws = null; }
    if (text) { show(text, kind); } else { hide(); }
    postState('closed', '');
  }
  function connectWs(){
    if (stopped) return;
    ensureTokenPlain().then(function(tok){
      if (stopped) return;
      // 先用令牌换 60 秒一次性票据，WebSocket URL 里只出现短时票据而非长期配对令牌
      fetch(api('/ws-ticket'), {method:'POST', headers:{'X-Capsule-Token':tok}, cache:'no-store', body:''})
        .then(function(r){ return r.ok ? r.json() : null; })
        .then(function(o){
          if (stopped) return;
          if (!o || !o.ticket) { postState('error', '无法获取连接票据'); show('无法获取连接票据', 'err'); return; }
          var proto = location.protocol === 'https:' ? 'wss://' : 'ws://';
          var url = proto + location.host + api('/ws') + '?ticket=' + encodeURIComponent(o.ticket);
          try { ws = new WebSocket(url); } catch(e){ postState('error', '浏览器无法建立连接'); return; }
          ws.onopen = function(){
            fails = 0;
            show('外网连接已确权：正在把会话交给电脑端…');
            postState('open', '');
            sendCred();
          };
          ws.onmessage = function(ev){ pushRaw(String(ev.data)); };
          ws.onclose = function(){
            if (stopped) return;
            ws = null;
            postState('closed', '');
            fails++;
            fetch(api('/health'), {cache:'no-store', headers:{'X-Capsule-Token':tok}}).then(function(r){
              if (r.status !== 403) return false;
              return r.text().then(function(t){ return t.indexOf('external connection disabled') >= 0; }, function(){ return false; });
            }, function(){ return false; }).catch(function(){ return false; }).then(function(disabled){
              if (stopped) return;
              if (disabled) { stopBridge('NAS 已关闭外网连接，请在 NAS 管理页开启「允许外网连接」后重试', 'err'); return; }
              if (fails >= 3) { stopBridge('浏览器端连接已断开，请点电脑客户端「测试连接」重新确权', 'err'); return; }
              show('浏览器端连接中断，正在重连…', 'err');
              setTimeout(connectWs, 1500 * fails);
            });
          };
        })
        .catch(function(){ postState('error', '无法获取连接票据'); show('无法获取连接票据', 'err'); });
    }, function(){
      postState('error', '当前飞牛账号不是 NAS 管理员，无法读取配对令牌');
      stopBridge('当前飞牛账号没有管理员权限，无法读取配对令牌', 'err');
    });
  }
  // 把浏览器里的飞牛会话交给电脑端，让页面关闭后电脑端仍能直连网关。
  function validSecret(s){
    return typeof s === 'string' && s.length >= 8 && s.length <= 8192 && !/\s/.test(s);
  }
  function fetchTimeout(url, ms){
    var ctrl = null;
    var init = {method: 'GET', cache: 'no-store'};
    try {
      if (window.AbortController) { ctrl = new AbortController(); init.signal = ctrl.signal; }
    } catch(e){}
    return new Promise(function(resolve){
      var done = false;
      var timer = setTimeout(function(){
        if (done) return;
        done = true;
        try { if (ctrl) ctrl.abort(); } catch(e){}
        resolve({timeout: true});
      }, ms);
      fetch(url, init).then(function(r){
        if (done) return;
        return r.text().then(function(t){
          if (done) return;
          done = true; clearTimeout(timer);
          resolve({status: r.status, ok: r.ok, text: t});
        });
      }, function(){
        if (done) return;
        done = true; clearTimeout(timer);
        resolve({error: true});
      });
    });
  }
  function tokenFrom(o){
    if (!o) return '';
    if (typeof o === 'string') return validSecret(o) ? o : '';
    var paths = [o.token, o.longToken, o.csrfToken, o.csrf_token,
      o.data && o.data.token, o.data && o.data.longToken,
      o.data && o.data.csrfToken, o.data && o.data.csrf_token,
      o.data && o.data.data && o.data.data.token,
      o.data && o.data.data && o.data.data.longToken];
    for (var i = 0; i < paths.length; i++) {
      if (validSecret(paths[i])) return paths[i];
    }
    return '';
  }
  function collectCred(){
    var out = {fnos: '', cookie: '', sources: [], meta: []};
    function addCookie(part){
      if (!part) return;
      var kv = String(part).trim();
      if (!/^(fnos-(long-)?token|ost|osrt)=.{4,}/.test(kv)) return;
      if (out.cookie.indexOf(kv) >= 0) return;
      out.cookie = out.cookie ? (out.cookie + '; ' + kv) : kv;
      out.sources.push('cookie');
    }
    // legacy 模式：fnos-token 是非 HttpOnly Cookie，可直接在页面内读取。
    try {
      var dnames = [];
      document.cookie.split(';').forEach(function(x){
        x = x.trim();
        if (!x) return;
        var eq = x.indexOf('=');
        if (eq > 0 && dnames.length < 8) dnames.push(x.slice(0, eq).replace(/[^A-Za-z0-9_-]/g, ''));
        if (/^fnos-(long-)?token=/.test(x)) addCookie(x);
      });
      out.meta.push('dc=' + (dnames.join('_') || 'none'));
      var m = /(?:^|;\s*)fnos-token=([^;]+)/.exec(document.cookie);
      if (m) {
        var t = m[1];
        try { t = decodeURIComponent(t); } catch(e){}
        if (validSecret(t)) { out.fnos = t; out.sources.push('docCookie'); }
      }
    } catch(e){}
    // ticket-cookie 模式下会话 Cookie 是 HttpOnly；同源页面仍可读取官方前端存的令牌。
    var lsKeys = [];
    ['fnos-token', 'fnos-long-token'].forEach(function(k){
      try {
        var v = localStorage.getItem(k);
        if (v) lsKeys.push(k + '=' + v.length);
        if (!validSecret(v)) return;
        if (k === 'fnos-token') {
          if (!out.fnos) { out.fnos = v; out.sources.push('localStorage'); }
        } else {
          addCookie(k + '=' + v);
        }
      } catch(e){}
    });
    out.meta.push('ls=' + (lsKeys.join('_') || 'none'));
    // 网关转发过来的白名单 Cookie（legacy 或 ost/osrt）与 NAS 端续票 Cookie。
    var remoteP = fetchTimeout(api('/api/remote'), 3000).then(function(r){
      if (!r || !r.ok) return r || {};
      var o = null;
      try { o = JSON.parse(r.text); } catch(e){ return r; }
      if (o && typeof o.cookie === 'string') {
        o.cookie.split(';').forEach(addCookie);
      }
      return r;
    });
    return Promise.all([remoteP]).then(function(res){
      var tokenP = Promise.resolve({skipped: true});
      // 已有可用 Cookie 时不再等待 /app/token；无 Cookie 时用有限时间尝试取令牌。
      if (!out.fnos && !out.cookie) {
        tokenP = fetchTimeout('/app/token', 2500).then(function(r){
          if (!r || !r.ok) return r || {};
          var cand = '';
          var tk = '';
          try {
            var jo = JSON.parse(r.text);
            cand = tokenFrom(jo);
            if (jo && typeof jo === 'object') {
              var ks = Object.keys(jo).slice(0, 8).map(function(k){
                var v = jo[k];
                return k.replace(/[^A-Za-z0-9_]/g, '') + ':' + (typeof v === 'object' && v ? 'obj' : String(v).length);
              });
              tk = ks.join('_');
            }
          } catch(e){
            var t = String(r.text || '').trim();
            if (t && t.length < 2048 && !/\s/.test(t)) cand = t;
            tk = 'raw:' + String(r.text || '').length;
          }
          out.meta.push('tk=' + (tk || 'empty'));
          if (validSecret(cand) && !out.fnos) {
            out.fnos = cand;
            out.sources.push('appToken');
          }
          return r;
        });
      }
      return tokenP.then(function(tr){
        out.diag = 'src=' + (out.sources.join(',') || 'none') +
          ',remote=' + (res[0] && res[0].status ? res[0].status : (res[0] && res[0].timeout ? 'timeout' : 'err')) +
          ',token=' + (tr.skipped ? 'skip' : tr.timeout ? 'timeout' : (tr.status || 'err')) +
          ';' + out.meta.join(';');
        return out;
      });
    });
  }
  var credRetry = null, credBusy = false, credDone = false, lastDiag = '';
  function postDiag(diag){
    if (!diag || diag === lastDiag) return;
    lastDiag = diag;
    fetch(base + '/state' + kq, {method:'POST', headers:{'Content-Type':'text/plain;charset=UTF-8'},
      body: JSON.stringify({state:'diag', diag: diag}), cache:'no-store'}).catch(function(){});
  }
  function scheduleCred(delay){
    if (stopped || credRetry || credBusy || credDone) return;
    credRetry = setTimeout(function(){ credRetry = null; sendCred(); }, delay);
  }
  function sendCred(){
    if (stopped || credBusy || credDone) return;
    credBusy = true;
    collectCred().then(function(c){
      if (stopped) { credBusy = false; return; }
      postDiag(c.diag);
      if (!c.fnos && !c.cookie) {
        credBusy = false;
        // 浏览器当前无法提供可复用会话：保持页面打开以维持桥接，同时定时重试
        show('外网连接已确权：尚未取得可复用会话，请保持此页面打开');
        scheduleCred(2000);
        return;
      }
      return post('/cred', {fnos: c.fnos, cookie: c.cookie, diag: c.diag}).then(function(r){
        credBusy = false;
        if (stopped) return;
        if (r && r.ok) {
          credDone = true;
          show('外网连接已确权：电脑端已获得会话，可关闭此页面', 'ok');
          return;
        }
        if (r && r.status === 403) {
          // 电脑端已取走会话（或确权窗口已过期），继续重试没有意义。
          credDone = true;
          show('外网连接已确权：电脑端已获得会话，可关闭此页面', 'ok');
          return;
        }
        scheduleCred(2000);
      });
    }).catch(function(){
      credBusy = false;
      scheduleCred(2000);
    });
  }
  function runHttp(c){
    var init = {method: c.method || 'POST', headers: {}, cache: 'no-store'};
    if (c.ct) init.headers['Content-Type'] = c.ct;
    if (c.token) init.headers['X-Capsule-Token'] = c.token;
    if (c.body != null) init.body = c.body;
    return fetch(c.path, init).then(function(r){
      return r.text().then(function(t){ return {id: c.id, status: r.status, text: t}; });
    }, function(){
      return {id: c.id, status: 0, text: '浏览器端请求失败'};
    }).then(function(res){ return post('/result', res).catch(function(){}); });
  }
  function poll(){
    if (stopped) return;
    fetch(base + '/poll' + kq + '&wait=20', {cache:'no-store'}).then(function(r){
      if (r.status === 410) { var e = new Error('gone'); e.gone = true; throw e; }
      if (!r.ok) throw new Error('bad');
      return r.json();
    }).then(function(o){
      pollFails = 0;
      var cmds = (o && o.cmds) || [];
      var chain = Promise.resolve();
      cmds.forEach(function(c){
        if (c.t === 'ws') {
          chain = chain.then(function(){ if (ws && ws.readyState === 1) { try { ws.send(c.text); } catch(e){} } });
        } else if (c.t === 'http') {
          chain = chain.then(function(){ return runHttp(c); });
        }
      });
      return chain.then(function(){ setTimeout(poll, 0); });
    }).catch(function(e){
      if (e && e.gone) { stopBridge('电脑端已结束本次外网连接', 'ok'); return; }
      pollFails++;
      if (pollFails >= 3) { stopBridge('', ''); return; }
      setTimeout(poll, 1000 * pollFails);
    });
  }
  document.getElementById('bmStop').onclick = function(){
    stopBridge('已结束本次外网连接，可关闭此页面', 'ok');
  };
  window.addEventListener('beforeunload', function(){
    if (!stopped && navigator.sendBeacon) {
      try { navigator.sendBeacon(base + '/state' + kq, JSON.stringify({state:'closed', msg:''})); } catch(e){}
    }
  });
  show('正在通过浏览器确认飞牛登录状态…');
  connectWs();
  poll();
})();

if (!window.__bridgeMode) {
  showSec(location.hash.slice(1) || 'overview');
  loadState();
  loadUsage();
  setInterval(function(){ loadState(true); }, 5000);
  setInterval(loadUsage, 5000);
  setInterval(function(){ if (curSec === 'clients') loadClients(); }, 5000);
}
</script>
</body>
</html>
`
