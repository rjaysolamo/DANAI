//! Rust-authored theme for the DANAI desktop engineering workspace.
//!
//! The stylesheet is embedded in Rust; no standalone HTML or CSS source file is used.

pub(crate) const CSS_VARIABLES: &str = "--danai-canvas:#0e0c0a;--danai-surface:#17130f;--danai-raised:#231c18;--danai-border:#3d2e25;--danai-text:#f2ebe5;--danai-muted:#a28f82;--danai-accent:#d65a31;--danai-warning:#e7b16f;--danai-danger:#dc6e5a";

pub(crate) const STYLE_SHEET: &str = r##"
:root{font-family:Inter,-apple-system,BlinkMacSystemFont,"Segoe UI",sans-serif;font-synthesis:none;text-rendering:optimizeLegibility;color:var(--danai-text);background:var(--danai-canvas)}
*{box-sizing:border-box}
html,body,#main{width:100%;height:100%;min-width:320px;margin:0;background:var(--danai-canvas)}
body{overflow:hidden;color:var(--danai-text)}
button,input,textarea{font:inherit}
button{cursor:pointer}
.workspace-app{height:100vh;min-height:480px;display:grid;grid-template-rows:48px minmax(0,1fr) 25px;background:radial-gradient(ellipse at 85% 4%,rgba(183,65,14,.10),transparent 35%),var(--danai-canvas);color:var(--danai-text)}
.app-toolbar{display:flex;align-items:center;gap:24px;padding:0 16px;border-bottom:1px solid var(--danai-border);background:#15120f;min-width:0}
.toolbar-brand{height:100%;display:flex;align-items:center;gap:9px;flex:0 0 205px}
.brand-mark{width:25px;height:25px;display:grid;place-items:center;border:1px solid rgba(214,90,49,.62);border-radius:7px;background:linear-gradient(145deg,rgba(214,90,49,.23),rgba(214,90,49,.05));color:#f08b65;font-size:13px;font-weight:800;box-shadow:0 0 18px rgba(183,65,14,.10)}
.toolbar-brand strong{font-size:12px;letter-spacing:1.8px}
.brand-divider{height:18px;width:1px;background:var(--danai-border);margin:0 4px}
.toolbar-workspace-label{font:8px ui-monospace,SFMono-Regular,monospace;letter-spacing:.8px;color:var(--danai-muted)}
.project-tab-strip{height:100%;display:flex;align-items:flex-end;gap:4px;min-width:0;flex:1}
.project-tab{max-width:260px;display:flex;align-items:center;gap:8px;height:34px;padding:0 12px;border:1px solid transparent;border-radius:7px 7px 0 0;color:var(--danai-muted);font-size:10px;white-space:nowrap;overflow:hidden;text-overflow:ellipsis}
.active-tab{border-color:var(--danai-border);border-bottom-color:#211a16;background:#211a16;color:var(--danai-text)}
.tab-dot,.status-dot,.assistant-status-dot,.status-bar-dot{display:inline-block;width:6px;height:6px;flex:0 0 6px;border-radius:50%;background:#d9774f;box-shadow:0 0 9px rgba(217,119,79,.42)}
.provider-tab-mark,.chip-provider-mark{color:#e69773;font:8px ui-monospace,SFMono-Regular,monospace}
.new-tab-button,.toolbar-icon,.assistant-menu-button,.icon-button{border:0;background:transparent;color:var(--danai-muted);border-radius:5px}
.new-tab-button{width:25px;height:25px;margin-bottom:5px;font-size:17px}
.new-tab-button:hover,.toolbar-icon:hover,.assistant-menu-button:hover,.icon-button:hover{background:var(--danai-raised);color:var(--danai-text)}
.toolbar-actions{display:flex;align-items:center;gap:11px;flex:0 0 auto}
.local-mode-indicator{display:flex;align-items:center;gap:7px;color:#d89a7b;font:8px ui-monospace,SFMono-Regular,monospace;letter-spacing:.6px}
.toolbar-icon{width:27px;height:27px;font-size:14px}
.workspace-grid{min-height:0;display:grid;grid-template-columns:205px 285px minmax(380px,1fr);overflow:hidden}
.navigation-sidebar{min-height:0;display:flex;flex-direction:column;overflow-y:auto;padding:13px 10px 9px;background:#15120f;border-right:1px solid var(--danai-border)}
.workspace-switcher{display:flex;align-items:center;gap:9px;margin:0 2px 13px;padding:9px 8px;border:1px solid var(--danai-border);border-radius:7px;background:var(--danai-surface)}
.workspace-avatar{width:27px;height:27px;display:grid;place-items:center;border-radius:6px;background:rgba(214,90,49,.16);color:#e47a53;font-size:11px;font-weight:700}
.workspace-switcher>div:nth-child(2){display:grid;gap:3px;min-width:0;flex:1}
.workspace-switcher strong{font-size:9px;font-weight:600}
.workspace-switcher span{font-size:8px;color:var(--danai-muted)}
.switcher-chevron{color:var(--danai-muted);font-size:13px}
.nav-group{display:grid;gap:2px;margin:8px 0 10px;padding-bottom:9px;border-bottom:1px solid rgba(61,46,37,.65)}
.nav-group-label,.section-label,.pane-kicker{margin:0 0 5px;padding:0 8px;color:#8b7769;font:8px ui-monospace,SFMono-Regular,monospace;letter-spacing:1.2px}
.side-item{height:30px;display:flex;align-items:center;gap:10px;padding:0 9px;border:1px solid transparent;border-radius:5px;background:transparent;color:var(--danai-muted);text-align:left;font-size:10px}
.side-item:hover{background:rgba(255,255,255,.025);color:var(--danai-text)}
.side-item.selected{background:linear-gradient(90deg,rgba(183,65,14,.21),rgba(183,65,14,.06));border-color:rgba(214,90,49,.17);color:#f0a080}
.side-glyph{width:15px;text-align:center;color:inherit;font-size:13px}
.assist-nav-group{border-bottom:0}
.sidebar-bottom{display:flex;align-items:center;gap:9px;margin-top:auto;padding:12px 7px 3px;border-top:1px solid var(--danai-border)}
.sidebar-status-mark{width:7px;height:7px;border-radius:50%;background:#d9774f;box-shadow:0 0 9px rgba(217,119,79,.4)}
.sidebar-bottom div:last-child{display:grid;gap:3px}
.sidebar-bottom strong{color:#e6a080;font:8px ui-monospace,SFMono-Regular,monospace;letter-spacing:.5px}
.sidebar-bottom span{color:var(--danai-muted);font-size:8px}
.repository-pane{min-width:0;min-height:0;display:flex;flex-direction:column;overflow-y:auto;background:#191512;border-right:1px solid var(--danai-border)}
.pane-heading{height:62px;flex:0 0 62px;display:flex;align-items:center;justify-content:space-between;padding:0 16px;border-bottom:1px solid var(--danai-border)}
.pane-heading .pane-kicker{padding:0;margin:0 0 5px}
.pane-heading h2{margin:0;font-size:12px;font-weight:620}
.pane-menu-dot{color:var(--danai-muted);font-size:16px;letter-spacing:2px}
.repository-input-card{padding:16px 14px 13px;border-bottom:1px solid var(--danai-border)}
.repository-input-card .section-label{padding:0;margin:0 0 9px}
.repository-url-input{width:100%;height:34px;padding:0 10px;border:1px solid #4a352a;border-radius:5px;outline:none;background:#100e0c;color:var(--danai-text);font-size:9px}
.repository-url-input:focus,.chat-composer:focus{border-color:#b85432;box-shadow:0 0 0 2px rgba(214,90,49,.10)}
.repository-url-input::placeholder,.chat-composer::placeholder{color:#76675d}
.add-repository-button{width:100%;height:31px;margin-top:7px;border:1px solid rgba(214,90,49,.4);border-radius:5px;background:rgba(183,65,14,.16);color:#e89a76;font-size:9px;font-weight:600}
.add-repository-button:hover{background:rgba(183,65,14,.25)}
.input-help{margin:8px 0 0;color:#8b796d;font-size:8px;line-height:1.5}
.repo-context-section,.provider-section{padding:14px;border-bottom:1px solid var(--danai-border)}
.section-heading-row{display:flex;align-items:center;justify-content:space-between;margin-bottom:10px}
.section-heading-row .section-label{padding:0;margin:0}
.item-count,.connection-count{color:#8b796d;font:8px ui-monospace,SFMono-Regular,monospace}
.empty-repository-card{display:grid;justify-items:center;gap:7px;padding:22px 13px;border:1px dashed #49372c;border-radius:6px;background:rgba(16,14,12,.46);text-align:center}
.empty-repo-icon{width:31px;height:31px;display:grid;place-items:center;border:1px solid #543b2c;border-radius:8px;color:#da815c;font-size:17px}
.empty-repository-card strong{font-size:9px;font-weight:600}
.empty-repository-card p{max-width:190px;margin:0;color:var(--danai-muted);font-size:8px;line-height:1.6}
.repository-context-card{display:flex;align-items:center;gap:8px;padding:9px;border:1px solid #50382b;border-radius:6px;background:rgba(183,65,14,.08)}
.repo-provider-mark,.provider-mark{width:26px;height:26px;display:grid;place-items:center;flex:0 0 26px;border:1px solid rgba(214,90,49,.33);border-radius:6px;color:#efa27e;font:8px ui-monospace,SFMono-Regular,monospace}
.repo-context-copy{min-width:0;display:grid;gap:4px;flex:1}
.repo-context-copy strong{overflow:hidden;text-overflow:ellipsis;white-space:nowrap;color:var(--danai-text);font-size:9px}
.repo-context-copy span{color:var(--danai-muted);font-size:8px}
.icon-button{width:24px;height:24px;font-size:15px}
.provider-section{padding-top:13px}
.provider-section .section-heading-row{margin-bottom:7px}
.provider-row{display:flex;align-items:center;gap:8px;padding:8px 0;border-top:1px solid rgba(61,46,37,.6)}
.provider-mark{background:rgba(255,255,255,.025);color:#d9c3b4}
.provider-copy{display:grid;gap:3px;min-width:0;flex:1}
.provider-copy strong{font-size:9px;font-weight:600}
.provider-copy span{color:var(--danai-muted);font-size:8px}
.connect-button{height:25px;padding:0 9px;border:1px solid #59402f;border-radius:4px;background:#211a15;color:#e79a78;font-size:8px}
.connect-button:hover{border-color:#b85432;background:rgba(183,65,14,.13)}
.repository-pane-footer{display:flex;align-items:flex-start;gap:7px;margin-top:auto;padding:12px 14px;color:#998475;font-size:8px;line-height:1.5}
.muted-dot{margin-top:2px;background:#bc875c;box-shadow:none}
.assistant-pane{min-width:0;min-height:0;display:grid;grid-template-rows:43px 43px minmax(0,1fr) auto;background:radial-gradient(ellipse at 52% 28%,rgba(183,65,14,.07),transparent 47%),#100e0c}
.assistant-tabs{display:flex;align-items:stretch;gap:3px;padding:0 12px;border-bottom:1px solid var(--danai-border);background:#17130f}
.assistant-tab{display:flex;align-items:center;gap:8px;padding:0 12px;border-bottom:2px solid transparent;color:var(--danai-muted);font-size:9px}
.selected-assistant-tab{border-bottom-color:#c45a36;color:var(--danai-text);background:rgba(183,65,14,.05)}
.assistant-tab-mark{width:17px;height:17px;display:grid;place-items:center;border-radius:5px;background:#8f381c;color:#fff0e8;font-size:9px;font-weight:700}
.new-session-tab{align-self:center;height:25px;padding:0 8px;border:0;border-radius:4px;background:transparent;color:var(--danai-muted);font-size:8px}
.new-session-tab:hover{background:var(--danai-raised);color:var(--danai-text)}
.assistant-toolbar-spacer{flex:1}
.session-mode-badge{align-self:center;padding:5px 7px;border:1px solid #57402d;border-radius:4px;background:rgba(183,65,14,.08);color:#e5a17d;font:7px ui-monospace,SFMono-Regular,monospace;letter-spacing:.7px}
.assistant-menu-button{align-self:center;width:25px;height:25px;font-size:14px;letter-spacing:2px}
.assistant-subheader{display:flex;align-items:center;justify-content:space-between;padding:0 18px;border-bottom:1px solid rgba(61,46,37,.65);background:rgba(21,18,15,.55)}
.assistant-subheader>div:first-child{display:flex;align-items:center;gap:8px}
.assistant-status-dot{background:#d9774f}
.assistant-subheader strong{font-size:9px;font-weight:600}
.assistant-subtitle{margin-left:5px;color:var(--danai-muted);font-size:8px}
.assistant-context-indicator{color:#927d6d;font:7px ui-monospace,SFMono-Regular,monospace;letter-spacing:.7px}
.conversation-area{min-height:0;overflow-y:auto;display:flex;flex-direction:column}
.conversation-welcome{position:relative;max-width:680px;width:100%;margin:auto;padding:42px 28px 36px;text-align:center}
.welcome-orbit{position:absolute;left:50%;top:22px;width:210px;height:112px;border:1px solid rgba(222,132,94,.12);border-radius:50%;pointer-events:none}
.orbit-one{transform:translateX(-50%) rotate(-19deg)}
.orbit-two{width:130px;height:190px;top:-18px;transform:translateX(-50%) rotate(38deg);border-color:rgba(222,132,94,.10)}
.welcome-core{position:relative;z-index:1;width:43px;height:43px;display:grid;place-items:center;margin:0 auto 18px;border:1px solid rgba(232,143,104,.55);border-radius:13px;background:linear-gradient(145deg,#b7410e,#722c16);color:#fff1e9;font-size:21px;font-weight:800;box-shadow:0 0 35px rgba(183,65,14,.18)}
.welcome-kicker{position:relative;margin:0 0 10px;color:#d9774f;font:8px ui-monospace,SFMono-Regular,monospace;letter-spacing:1.3px}
.conversation-welcome h1{position:relative;margin:0;color:#f3eae3;font-size:clamp(21px,2.6vw,29px);font-weight:580;letter-spacing:-.9px}
.welcome-description{position:relative;max-width:440px;margin:10px auto 25px;color:var(--danai-muted);font-size:10px;line-height:1.7}
.suggestion-grid{position:relative;display:grid;grid-template-columns:repeat(3,minmax(0,1fr));gap:8px;text-align:left}
.suggestion-card{min-height:83px;display:flex;flex-direction:column;align-items:flex-start;gap:6px;padding:11px;border:1px solid var(--danai-border);border-radius:7px;background:rgba(28,22,18,.68);color:var(--danai-text);text-align:left}
.suggestion-card:hover{border-color:#76503b;background:rgba(183,65,14,.08)}
.suggestion-card span{color:#d9774f;font:7px ui-monospace,SFMono-Regular,monospace;letter-spacing:.6px}
.suggestion-card strong{font-size:9px;font-weight:600}
.suggestion-card small{color:var(--danai-muted);font-size:8px;line-height:1.4}
.message-list{width:min(780px,100%);margin:0 auto;padding:24px 26px 30px}
.message-row{display:flex;gap:10px;margin:0 0 19px}
.message-avatar{width:25px;height:25px;display:grid;place-items:center;flex:0 0 25px;border:1px solid #65432f;border-radius:7px;background:#251913;color:#e99b76;font:7px ui-monospace,SFMono-Regular,monospace}
.user-message .message-avatar{border-color:#4a3930;background:#1e1915;color:#e4d2c6}
.message-body{min-width:0;max-width:650px;flex:1;padding-top:2px}
.message-author{color:#b38d78;font:7px ui-monospace,SFMono-Regular,monospace;letter-spacing:.8px}
.message-body p{margin:6px 0 0;color:#e4d8ce;font-size:10px;line-height:1.7;white-space:pre-wrap;overflow-wrap:anywhere}
.workspace-message .message-body p{color:#baaa9e}
.composer-shell{width:min(850px,calc(100% - 34px));margin:0 auto 15px;padding:10px 12px 9px;border:1px solid #62432f;border-radius:9px;background:linear-gradient(180deg,#211a15,#191410);box-shadow:0 10px 32px rgba(0,0,0,.18),0 0 0 1px rgba(183,65,14,.06)}
.composer-shell:focus-within{border-color:#ae5836;box-shadow:0 0 0 2px rgba(214,90,49,.10),0 10px 32px rgba(0,0,0,.18)}
.composer-context-row{display:flex;align-items:center;gap:9px;margin:0 0 5px}
.composer-context-label{color:#997e6c;font:7px ui-monospace,SFMono-Regular,monospace;letter-spacing:.8px}
.composer-repository-chip{display:flex;align-items:center;gap:5px;padding:3px 6px;border:1px solid #59402f;border-radius:4px;color:#e3ad8f;font-size:7px}
.composer-no-context{color:#76675d;font-size:7px}
.chat-composer{width:100%;min-height:54px;max-height:130px;resize:vertical;padding:7px 3px;border:0;outline:0;background:transparent;color:var(--danai-text);font-size:10px;line-height:1.6}
.chat-composer:focus{border:0;box-shadow:none}
.composer-toolbar{display:flex;align-items:center;justify-content:space-between;gap:10px;padding-top:7px;border-top:1px solid rgba(61,46,37,.7)}
.composer-toolbar>div{display:flex;align-items:center;gap:12px}
.composer-hint,.composer-shortcut{color:#8e7b6e;font-size:7px}
.consent-toggle{height:25px;padding:0 8px;border:1px solid #59402f;border-radius:4px;background:#1a1511;color:#b69a87;font:7px ui-monospace,SFMono-Regular,monospace;letter-spacing:.25px}
.consent-toggle:hover{border-color:#a65334;color:#efb091}
.consent-toggle.consent-enabled{border-color:#a65334;background:rgba(183,65,14,.18);color:#f0a17e}
.composer-shortcut{font:7px ui-monospace,SFMono-Regular,monospace;letter-spacing:.5px}
.send-button{height:27px;padding:0 12px;border:1px solid #c15a34;border-radius:5px;background:linear-gradient(135deg,#b7410e,#8d3516);color:#fff1e9;font-size:8px;font-weight:650}
.send-button:hover:not(:disabled){filter:brightness(1.12)}
.send-button:disabled{opacity:.4;cursor:not-allowed}
.status-bar{display:flex;align-items:center;justify-content:space-between;gap:10px;padding:0 12px;border-top:1px solid var(--danai-border);background:#15120f;color:#8b796d;font:7px ui-monospace,SFMono-Regular,monospace;letter-spacing:.4px}
.status-bar>div{display:flex;align-items:center;gap:7px}
.status-bar-dot{width:5px;height:5px;flex-basis:5px}
.status-separator{color:#58483c}
.modal-backdrop{position:fixed;inset:0;z-index:20;display:grid;place-items:center;padding:20px;background:rgba(5,4,3,.76);backdrop-filter:blur(5px)}
.connection-modal{width:min(430px,100%);padding:22px;border:1px solid #62432f;border-radius:10px;background:#1b1511;box-shadow:0 25px 90px rgba(0,0,0,.5)}
.connection-modal-heading{display:flex;align-items:center;gap:11px}
.modal-provider-mark{width:33px;height:33px;flex-basis:33px}
.connection-modal-heading .pane-kicker{padding:0;margin:0 0 5px}
.connection-modal-heading h2{margin:0;font-size:17px;font-weight:620}
.modal-close{margin-left:auto}
.connection-modal-copy{margin:18px 0;color:#d3c2b6;font-size:10px;line-height:1.7}
.connection-requirements{padding:13px;border:1px solid #513a2c;border-radius:6px;background:rgba(183,65,14,.08)}
.connection-requirements strong{color:#e9a17e;font-size:9px}
.connection-requirements p{margin:7px 0 0;color:var(--danai-muted);font-size:9px;line-height:1.7}
.connection-safety-note{margin:13px 0;color:#ad9889;font-size:8px;line-height:1.6}
.modal-dismiss-button{width:100%;height:31px;border:1px solid #6c4934;border-radius:5px;background:#2a1c15;color:#efad8d;font-size:9px}
@media(max-width:1050px){.workspace-grid{grid-template-columns:178px 250px minmax(340px,1fr)}.toolbar-brand{flex-basis:180px}.app-toolbar{gap:12px}.assistant-context-indicator{display:none}}
@media(max-width:820px){.workspace-grid{grid-template-columns:58px 220px minmax(320px,1fr)}.navigation-sidebar{padding:12px 6px}.workspace-switcher{justify-content:center;padding:6px}.workspace-switcher>div:nth-child(2),.switcher-chevron,.nav-group-label,.side-item:not(.selected) span:last-child,.sidebar-bottom div:last-child{display:none}.side-item{justify-content:center;padding:0}.side-item.selected{font-size:0}.side-item.selected .side-glyph{font-size:14px}.nav-group{justify-items:center}.side-item{width:38px}.sidebar-bottom{justify-content:center;padding:12px 0}}
@media(max-width:650px){.app-toolbar{padding:0 9px}.toolbar-brand{flex:0 0 auto}.toolbar-workspace-label,.brand-divider,.local-mode-indicator{display:none}.workspace-grid{grid-template-columns:47px minmax(0,1fr)}.repository-pane{display:none}.assistant-pane{grid-column:2}.assistant-subtitle,.assistant-context-indicator{display:none}.conversation-welcome{padding:30px 13px}.suggestion-grid{grid-template-columns:1fr}.suggestion-card{min-height:57px}.message-list{padding:20px 14px}.composer-shell{width:calc(100% - 18px);margin-bottom:9px}.status-bar>div:last-child{display:none}.session-mode-badge{display:none}}
"##;
