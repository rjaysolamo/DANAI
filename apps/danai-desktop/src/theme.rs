//! Rust-authored visual theme for the DANAI native desktop host.
//!
//! The stylesheet is embedded in Rust so the application has no standalone CSS source file.

pub(crate) const CSS_VARIABLES: &str = "--danai-canvas:#0e0c0a;--danai-surface:#17130f;--danai-raised:#231c18;--danai-border:#3d2e25;--danai-text:#f2ebe5;--danai-muted:#a28f82;--danai-accent:#d65a31;--danai-warning:#e7b16f;--danai-danger:#dc6e5a";

pub(crate) const STYLE_SHEET: &str = r##"
:root{font-family:Inter,-apple-system,BlinkMacSystemFont,"Segoe UI",sans-serif;font-synthesis:none;text-rendering:optimizeLegibility}
*{box-sizing:border-box}
html,body,#main{margin:0;min-width:320px;min-height:100%;background:#11100f}
body{color:var(--danai-text)}
.app-window{min-height:100vh;display:grid;grid-template-columns:248px minmax(0,1fr);background:radial-gradient(ellipse at 78% 6%,rgba(183,65,14,.12),transparent 34%),var(--danai-canvas);color:var(--danai-text)}
.sidebar{min-height:100vh;display:flex;flex-direction:column;padding:27px 17px 18px;background:rgba(21,19,17,.96);border-right:1px solid var(--danai-border)}
.brand{display:flex;align-items:center;gap:11px;padding:0 7px 27px}
.brand-mark{width:35px;height:35px;display:grid;place-items:center;border:1px solid rgba(214,90,49,.62);border-radius:10px;background:linear-gradient(145deg,rgba(214,90,49,.22),rgba(214,90,49,.06));color:#f08b65;font-size:18px;font-weight:800;letter-spacing:-1px;box-shadow:0 0 24px rgba(183,65,14,.12)}
.brand-copy{display:grid;gap:3px}
.brand-copy strong{font-size:15px;letter-spacing:2px}
.brand-copy span{font-size:8px;letter-spacing:1.1px;color:var(--danai-muted)}
.workspace-card{display:flex;align-items:center;gap:10px;padding:11px;border:1px solid var(--danai-border);border-radius:8px;background:var(--danai-surface)}
.workspace-avatar{width:29px;height:29px;display:grid;place-items:center;border-radius:7px;background:rgba(214,90,49,.15);color:#e47a53;font-size:12px;font-weight:700}
.workspace-card div:nth-child(2){display:grid;gap:4px;min-width:0;flex:1}
.workspace-card strong{font-size:10px}
.workspace-card span{font-size:9px;color:var(--danai-muted)}
.workspace-chevron{color:var(--danai-muted);font-size:15px}
.nav-caption{margin:30px 9px 10px;color:var(--danai-muted);font:9px ui-monospace,SFMono-Regular,monospace;letter-spacing:1.3px}
.sidebar nav{display:grid;gap:5px}
.nav-item{display:flex;align-items:center;gap:11px;padding:11px 10px;border:1px solid transparent;border-radius:6px;color:var(--danai-muted);font-size:11px}
.nav-item.active{color:#f0a080;border-color:rgba(214,90,49,.22);background:linear-gradient(90deg,rgba(183,65,14,.19),rgba(183,65,14,.06))}
.nav-symbol{width:17px;color:inherit;text-align:center;font-size:14px}
.sidebar-footer{display:flex;align-items:center;gap:10px;margin-top:auto;padding:13px 10px;border-top:1px solid var(--danai-border)}
.host-indicator,.status-dot{width:7px;height:7px;flex:0 0 7px;border-radius:50%;background:#d9774f;box-shadow:0 0 10px rgba(217,119,79,.45)}
.sidebar-footer div:last-child{display:grid;gap:4px}
.sidebar-footer strong{font:9px ui-monospace,SFMono-Regular,monospace;color:#e6a080;letter-spacing:.4px}
.sidebar-footer span{font-size:9px;color:var(--danai-muted)}
.main-panel{min-width:0;display:flex;flex-direction:column}
.topbar{height:62px;display:flex;justify-content:space-between;align-items:center;padding:0 42px;border-bottom:1px solid var(--danai-border);font:9px ui-monospace,SFMono-Regular,monospace;letter-spacing:.7px;color:var(--danai-muted)}
.topbar>div:first-child{display:flex;gap:10px;align-items:center}
.topbar strong{color:var(--danai-text);font-weight:600}
.breadcrumb-separator{color:#675247}
.topbar-status{display:flex;align-items:center;gap:8px;color:#d89a7b}
.status-dot{width:6px;height:6px;flex-basis:6px}
.page-content{width:min(1160px,100%);margin:0 auto;padding:43px 42px 23px}
.page-heading{display:flex;align-items:flex-end;justify-content:space-between;gap:20px;margin-bottom:24px}
.eyebrow{margin:0 0 11px;color:#d9774f;font:9px ui-monospace,SFMono-Regular,monospace;letter-spacing:1.35px}
.page-heading h1{margin:0;color:var(--danai-text);font-size:clamp(27px,3vw,36px);font-weight:650;letter-spacing:-1.4px}
.page-description{max-width:560px;margin:10px 0 0;color:var(--danai-muted);font-size:12px;line-height:1.7}
.edition-label,.section-tag{padding:7px 9px;border:1px solid rgba(214,90,49,.32);border-radius:4px;background:rgba(183,65,14,.1);color:#e79a78;font:8px ui-monospace,SFMono-Regular,monospace;letter-spacing:.8px;white-space:nowrap}
.hero-card{position:relative;display:flex;align-items:center;justify-content:space-between;gap:24px;min-height:250px;overflow:hidden;padding:32px 36px;border:1px solid #473329;border-radius:11px;background:radial-gradient(ellipse at 78% 50%,rgba(183,65,14,.18),transparent 42%),linear-gradient(115deg,#211a16,#181513 68%,#211713);box-shadow:0 18px 60px rgba(0,0,0,.14)}
.hero-copy{position:relative;z-index:1;max-width:590px}
.hero-kicker{margin:0 0 15px;color:#e28a66;font:9px ui-monospace,SFMono-Regular,monospace;letter-spacing:1.2px}
.hero-copy h2{max-width:540px;margin:0;color:#f5eee8;font-size:clamp(27px,3vw,39px);font-weight:650;letter-spacing:-1.4px;line-height:1.12;white-space:pre-line}
.hero-copy>p:not(.hero-kicker){max-width:530px;margin:13px 0 19px;color:#b7a69a;font-size:11px;line-height:1.8}
.hero-status{display:inline-flex;align-items:center;gap:8px;color:#d4b2a0;font:8px ui-monospace,SFMono-Regular,monospace;letter-spacing:.7px}
.hero-status-mark{width:17px;height:17px;display:grid;place-items:center;border:1px solid rgba(214,90,49,.55);border-radius:50%;color:#ec956f;font-size:10px}
.hero-art{position:relative;width:190px;height:190px;flex:0 0 190px;display:grid;place-items:center}
.orbit{position:absolute;border:1px solid rgba(222,132,94,.2);border-radius:50%;transform:rotate(-22deg)}
.orbit-outer{width:180px;height:118px}
.orbit-inner{width:133px;height:166px;transform:rotate(38deg);border-color:rgba(222,132,94,.28)}
.core-mark{width:76px;height:76px;display:grid;place-items:center;border:1px solid rgba(232,143,104,.65);border-radius:21px;background:linear-gradient(145deg,#b7410e,#722c16);color:#fff1e9;font-size:39px;font-weight:800;letter-spacing:-4px;box-shadow:0 0 45px rgba(183,65,14,.24),inset 0 1px rgba(255,255,255,.18)}
.art-label{position:absolute;bottom:0;color:#b58b77;font:8px ui-monospace,SFMono-Regular,monospace;letter-spacing:1px}
.metrics-grid{display:grid;grid-template-columns:repeat(3,minmax(0,1fr));gap:12px;margin-top:15px}
.metric-card,.details-card{border:1px solid var(--danai-border);border-radius:9px;background:var(--danai-surface)}
.metric-card{min-height:151px;display:flex;flex-direction:column;align-items:flex-start;padding:17px}
.metric-label{color:var(--danai-muted);font:8px ui-monospace,SFMono-Regular,monospace;letter-spacing:1px}
.metric-card strong{margin-top:14px;color:#e58b68;font-size:23px;font-weight:650;letter-spacing:-.6px}
.metric-card p{margin:6px 0 12px;color:var(--danai-muted);font-size:10px;line-height:1.55}
.metric-foot{margin-top:auto;color:#73594b;font:8px ui-monospace,SFMono-Regular,monospace;letter-spacing:.6px}
.details-grid{display:grid;grid-template-columns:1.1fr .9fr;gap:12px;margin-top:12px}
.details-card{padding:18px 19px}
.section-heading{display:flex;justify-content:space-between;align-items:center;gap:12px;margin-bottom:11px}
.section-heading .eyebrow{margin-bottom:6px}
.section-heading h3{margin:0;font-size:15px;font-weight:620;letter-spacing:-.3px}
.foundation-row{display:flex;align-items:center;gap:12px;padding:11px 0;border-top:1px solid var(--danai-border)}
.foundation-icon{width:25px;height:25px;display:grid;place-items:center;border:1px solid #50392d;border-radius:6px;color:#df865f;font:9px ui-monospace,SFMono-Regular,monospace}
.foundation-row strong{font-size:10px;font-weight:600}
.foundation-row p{margin:4px 0 0;color:var(--danai-muted);font-size:9px}
.integration-row{display:flex;justify-content:space-between;gap:10px;padding:12px 0;border-top:1px solid var(--danai-border);font-size:10px;color:#d8cec6}
.integration-row strong{font:8px ui-monospace,SFMono-Regular,monospace;letter-spacing:.5px}
.state-ready{color:#e29a76}
.state-pending{color:#e6bb79}
.state-muted{color:var(--danai-muted)}
.integration-note{margin:7px 0 0;color:var(--danai-muted);font-size:9px;line-height:1.6}
.page-footer{display:flex;justify-content:space-between;gap:12px;margin-top:21px;padding-top:13px;border-top:1px solid var(--danai-border);color:#78685e;font:8px ui-monospace,SFMono-Regular,monospace;letter-spacing:.6px}
@media(max-width:900px){.app-window{grid-template-columns:205px minmax(0,1fr)}.sidebar{padding:22px 12px 15px}.page-content{padding:32px 24px 20px}.topbar{padding:0 24px}.hero-card{padding:25px}.hero-art{width:130px;height:150px;flex-basis:130px}.orbit-outer{width:130px}.orbit-inner{height:130px}.details-grid{grid-template-columns:1fr}}
@media(max-width:640px){.app-window{grid-template-columns:58px minmax(0,1fr)}.sidebar{padding:15px 6px}.brand{justify-content:center;padding:0 0 22px}.brand-copy,.workspace-card,.nav-caption,.nav-item:not(.active),.sidebar-footer div:last-child{display:none}.nav-item{justify-content:center;padding:12px 0}.nav-symbol{font-size:16px}.sidebar-footer{justify-content:center;padding:13px 0}.page-content{padding:24px 13px}.topbar{height:50px;padding:0 13px}.page-heading{align-items:flex-start;flex-direction:column}.edition-label{white-space:normal}.hero-card{min-height:0;padding:22px}.hero-art{display:none}.hero-copy h2{font-size:29px}.metrics-grid{grid-template-columns:1fr}.metric-card{min-height:125px}.details-grid{grid-template-columns:1fr}.page-footer{flex-direction:column}}
"##;
