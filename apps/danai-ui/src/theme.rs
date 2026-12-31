//! Renderer theme embedded into the Rust Leptos view.
//!
//! The browser webview still interprets CSS, but the project no longer keeps a
//! separately authored stylesheet file. The theme is versioned with the Rust UI.

pub(crate) const STYLE_SHEET: &str = r##"
:root{font-family:Inter,ui-sans-serif,system-ui,sans-serif;color:var(--danai-text,#edf0eb);background:var(--danai-canvas,#0e1110);font-synthesis:none;text-rendering:optimizeLegibility}*{box-sizing:border-box}body{margin:0;min-width:320px}.danai-shell{min-height:100vh;display:flex;background:var(--danai-canvas);color:var(--danai-text)}.sidebar{width:244px;flex:0 0 244px;display:flex;flex-direction:column;padding:25px 15px 16px;background:var(--danai-surface);border-right:1px solid var(--danai-border)}.brand{display:flex;align-items:center;gap:10px;padding:0 12px 28px;font-size:19px;font-weight:750;letter-spacing:2px}.brand-mark,.workspace-glyph{display:grid;place-items:center;width:27px;height:27px;border:1px solid var(--danai-accent);border-radius:7px;color:var(--danai-accent);font-size:13px}.workspace-switch{display:flex;gap:10px;align-items:center;padding:11px;border:1px solid var(--danai-border);border-radius:8px}.workspace-switch>div:last-child,.operator>span:last-child{display:flex;flex-direction:column;gap:3px}.workspace-switch strong,.operator strong{font-size:11px}.workspace-switch small,.operator small{font-size:9px;color:var(--danai-muted)}.nav-caption,.eyebrow{font:500 9px ui-monospace,monospace;letter-spacing:1.3px;color:var(--danai-muted)}.nav-caption{margin:30px 12px 9px}.sidebar nav{display:grid;gap:4px}.nav-item{display:flex;align-items:center;gap:10px;text-align:left;padding:11px 12px;border:0;border-radius:6px;background:transparent;color:var(--danai-muted);font:500 11px inherit;cursor:pointer}.nav-item.active{background:var(--danai-raised);color:var(--danai-accent)}.nav-indicator{font-size:15px}.sidebar-bottom{margin-top:auto}.host-state{padding:13px;border:1px solid var(--danai-border);border-radius:8px;display:grid;gap:8px;margin-bottom:14px}.host-state strong{font:500 9px ui-monospace,monospace}.host-state small{font-size:9px;color:var(--danai-muted)}.state-dot{width:6px;height:6px;border-radius:50%;background:var(--danai-warning)}.operator{border-top:1px solid var(--danai-border);padding:14px 5px 0;display:flex;align-items:center;gap:9px}.operator-avatar{display:grid;place-items:center;width:28px;height:28px;border-radius:50%;background:var(--danai-raised);color:var(--danai-accent);font-size:9px}.main-panel{min-width:0;flex:1}.topbar{height:62px;padding:0 42px;display:flex;justify-content:space-between;align-items:center;border-bottom:1px solid var(--danai-border);font-size:10px;color:var(--danai-muted)}.environment{font:9px ui-monospace,monospace;color:var(--danai-warning)}.page{max-width:1360px;margin:auto;padding:38px 42px}.page-heading{display:flex;justify-content:space-between;align-items:flex-end;margin-bottom:22px}.eyebrow{color:var(--danai-accent)}h1{font-size:31px;letter-spacing:-1.2px;margin:10px 0 5px}.subheading,.card-copy{font-size:11px;color:var(--danai-muted);line-height:1.6}.primary-button,.secondary-button{border-radius:6px;padding:10px 14px;font-size:10px;font-weight:650;cursor:pointer}.primary-button{background:var(--danai-accent);border:1px solid var(--danai-accent);color:var(--danai-canvas)}.secondary-button{background:var(--danai-raised);border:1px solid var(--danai-border);color:var(--danai-text)}.preview-note{padding:11px 13px;border:1px solid var(--danai-border);background:var(--danai-raised);border-radius:6px;font-size:10px;color:#c8b98f;margin-bottom:23px}.preview-note strong{color:var(--danai-warning);margin-right:6px}.metric-grid{display:grid;grid-template-columns:repeat(4,minmax(0,1fr));gap:11px;margin-bottom:18px}.metric,.work-card{background:var(--danai-surface);border:1px solid var(--danai-border);border-radius:8px;padding:17px}.metric{display:grid;gap:12px}.metric>span{font:9px ui-monospace,monospace;color:var(--danai-muted);letter-spacing:1px}.metric>strong{font-size:27px}.metric>small{font-size:9px;color:var(--danai-muted)}.card-heading{display:flex;justify-content:space-between;align-items:center;gap:15px}.card-heading h2,.work-card h2{font-size:16px;letter-spacing:-.3px;margin:8px 0}.status{font:9px ui-monospace,monospace;color:var(--danai-muted);padding:6px 8px;border:1px solid var(--danai-border);border-radius:4px}.status.waiting{color:var(--danai-warning);border-color:var(--danai-border)}.steps{display:flex;gap:9px;margin:23px 0 17px}.step{flex:1;padding:11px;border:1px solid var(--danai-border);border-radius:5px;color:var(--danai-muted);font:9px ui-monospace,monospace}.step.done{color:var(--danai-accent);border-color:var(--danai-accent)}.step.current{color:var(--danai-warning);border-color:#594a2e}.card-footer{display:flex;justify-content:space-between;align-items:center;border-top:1px solid var(--danai-border);padding-top:14px;color:var(--danai-muted);font-size:9px}.filter-row{display:flex;gap:6px;margin:18px 0}.filter{background:transparent;color:var(--danai-muted);border:1px solid var(--danai-border);border-radius:4px;padding:7px 10px;font-size:9px}.filter.selected{color:var(--danai-accent);border-color:var(--danai-accent)}.task-line{display:flex;gap:16px;align-items:center;padding:13px 0;border-top:1px solid var(--danai-border);font-size:10px}.task-line strong{font:10px ui-monospace,monospace}.task-line span{flex:1;color:var(--danai-muted)}.task-line em{font-style:normal;color:var(--danai-warning);font-size:9px}.modal-backdrop{position:fixed;inset:0;background:#000a;display:grid;place-items:center;padding:20px}.intake-modal{width:min(440px,100%);padding:22px;background:var(--danai-surface);border:1px solid var(--danai-border);border-radius:9px}.close-button{border:0;background:none;color:var(--danai-muted);font-size:20px;cursor:pointer}@media(max-width:900px){.sidebar{width:190px;flex-basis:190px}.page{padding:26px 22px}.topbar{padding:0 22px}.metric-grid{grid-template-columns:repeat(2,1fr)}}@media(max-width:620px){.sidebar{width:58px;flex-basis:58px;padding:16px 6px}.brand{padding:0 8px 25px}.brand>span:last-child,.workspace-switch>div:last-child,.nav-caption,.nav-item:not(.active),.nav-item.active{font-size:0}.workspace-switch{justify-content:center;padding:7px}.sidebar nav{justify-items:center}.nav-item{width:42px;justify-content:center;padding:12px 0}.nav-indicator{font-size:16px}.host-state,.operator>span:last-child{display:none}.operator{justify-content:center}.topbar{padding:0 13px}.page{padding:23px 13px}.page-heading{align-items:flex-start;gap:12px}.page-heading h1{font-size:24px}.page-heading .primary-button{white-space:nowrap;padding:9px}.metric-grid{gap:7px}.metric{padding:12px}.metric>strong{font-size:22px}.steps{overflow:auto}.step{min-width:112px}.card-footer{align-items:flex-start;gap:10px;flex-direction:column}}
/* Workspace architecture explorer */
.architecture-metrics{display:grid;grid-template-columns:repeat(3,minmax(0,1fr));gap:11px;margin-bottom:16px}
.architecture-metric{display:grid;gap:10px;padding:15px 17px;background:var(--danai-surface);border:1px solid var(--danai-border);border-radius:8px}
.architecture-metric>span{font:9px ui-monospace,monospace;color:var(--danai-muted);letter-spacing:1px}
.architecture-metric>strong{font-size:25px;letter-spacing:-.6px}
.architecture-metric>small{font-size:9px;color:var(--danai-muted)}
.architecture-card{padding:20px}
.architecture-title{display:flex;justify-content:space-between;align-items:flex-start;gap:20px;padding-bottom:16px;border-bottom:1px solid var(--danai-border)}
.architecture-title h2{font:600 17px ui-monospace,monospace;margin:8px 0}
.architecture-title .card-copy{margin:0}
.tree-root{padding:18px 4px 4px;font:11px ui-monospace,SFMono-Regular,monospace}
.tree-folder,.tree-leaf{display:flex;align-items:center;min-height:35px;gap:10px}
.tree-root-folder{padding:0 0 9px;font-size:12px}
.tree-group{margin-left:9px;padding-left:13px;border-left:1px solid var(--danai-border)}
.tree-folder{color:var(--danai-text)}
.tree-chevron{color:var(--danai-accent);font-size:13px}
.tree-branch{width:28px;flex:0 0 28px;color:var(--danai-muted);text-align:center}
.tree-count{margin-left:auto;color:var(--danai-muted);font:9px ui-monospace,monospace}
.tree-children{margin-left:20px;padding-left:18px;border-left:1px solid var(--danai-border)}
.tree-leaf{flex-wrap:wrap;padding:5px 0;border-bottom:1px solid color-mix(in srgb,var(--danai-border) 55%,transparent);gap:8px}
.tree-leaf strong{font-size:10px;font-weight:600;white-space:nowrap}
.tree-role{margin-left:auto;color:var(--danai-muted);font:9px ui-sans-serif,system-ui,sans-serif;text-align:right}
.tree-file strong{color:var(--danai-accent)}
.architecture-boundaries{display:grid;grid-template-columns:repeat(4,minmax(0,1fr));gap:10px;margin-top:14px}
.boundary-card{display:grid;align-content:start;gap:9px;min-height:132px;padding:15px;background:var(--danai-surface);border:1px solid var(--danai-border);border-radius:8px}
.boundary-index{font:9px ui-monospace,monospace;color:var(--danai-accent)}
.boundary-card strong{font-size:11px}
.boundary-card p{margin:0;color:var(--danai-muted);font-size:9px;line-height:1.6}
.architecture-footnote{margin:12px 2px 0;color:var(--danai-muted);font-size:9px;line-height:1.6}
@media(max-width:1000px){.architecture-boundaries{grid-template-columns:repeat(2,minmax(0,1fr))}.tree-role{width:100%;margin-left:46px;text-align:left}}
@media(max-width:620px){.architecture-metrics{grid-template-columns:1fr}.architecture-metric{grid-template-columns:1fr auto;align-items:center}.architecture-metric>small{grid-column:1/-1}.architecture-title{flex-direction:column;gap:10px}.architecture-card{padding:13px}.tree-root{font-size:10px}.tree-group{margin-left:3px;padding-left:5px}.tree-children{margin-left:9px;padding-left:8px}.tree-branch{width:20px;flex-basis:20px}.tree-leaf{gap:5px}.tree-leaf strong{font-size:9px}.tree-role{margin-left:33px;font-size:8px}.architecture-boundaries{grid-template-columns:1fr 1fr;gap:7px}.boundary-card{padding:11px;min-height:145px}}
.host-connection-card{margin-bottom:18px}
.host-connect-fields{display:grid;grid-template-columns:minmax(180px,1fr) minmax(180px,1fr) auto;gap:10px;align-items:end;margin-top:15px}
.host-connect-fields label{display:grid;gap:6px;color:var(--danai-muted);font:9px ui-monospace,monospace}
.host-connect-fields input{width:100%;min-width:0;padding:10px 11px;border:1px solid var(--danai-border);border-radius:5px;background:var(--danai-raised);color:var(--danai-text);font:10px ui-monospace,monospace}
.host-connect-fields input:focus{outline:1px solid var(--danai-accent);border-color:var(--danai-accent)}
.host-connection-status{margin:12px 0 0;color:var(--danai-muted);font:9px ui-monospace,monospace}
@media(max-width:760px){.host-connect-fields{grid-template-columns:1fr}.host-connect-fields button{justify-self:start}}

.provider-connections-card{margin-bottom:18px}
.provider-connections-grid{display:grid;grid-template-columns:1fr 1fr;gap:10px;margin-top:14px}
.provider-connection{display:flex;align-items:center;justify-content:space-between;gap:12px;min-width:0;padding:13px;border:1px solid var(--danai-border);border-radius:6px;background:var(--danai-raised)}
.provider-identity{display:grid;gap:5px;min-width:0}
.provider-identity strong{font-size:12px;color:var(--danai-text)}
.provider-identity small{font:9px ui-monospace,monospace;color:var(--danai-muted);overflow-wrap:anywhere}
.provider-actions{display:flex;flex-wrap:wrap;justify-content:flex-end;gap:5px}
.quiet-button{border:1px solid var(--danai-border);border-radius:5px;background:transparent;color:var(--danai-muted);padding:7px 9px;font-size:9px;cursor:pointer}
.quiet-button:hover{border-color:var(--danai-accent);color:var(--danai-text)}
.provider-toolbar{display:flex;flex-wrap:wrap;gap:7px;margin-top:12px}
.repository-browser{margin-top:14px;padding-top:13px;border-top:1px solid var(--danai-border)}
.repository-browser-heading{display:flex;justify-content:space-between;gap:12px;margin-bottom:8px}
.repository-browser-heading strong{font-size:11px}
.repository-browser-heading span{font:9px ui-monospace,monospace;color:var(--danai-muted)}
.repository-row-container{display:flex;align-items:center;gap:8px;border-bottom:1px solid var(--danai-border)}
.repository-row{display:flex;align-items:center;flex:1;min-width:0;text-align:left;padding:9px 8px;border:0;background:transparent;color:var(--danai-text);cursor:pointer}
.repository-row.selected{background:var(--danai-raised);outline:1px solid var(--danai-accent)}
.repository-row-main{display:grid;gap:4px;min-width:0}
.repository-row-main strong{font-size:10px;overflow-wrap:anywhere}
.repository-row-main small{font:9px ui-monospace,monospace;color:var(--danai-muted)}
.repository-open-link{flex:none;color:var(--danai-muted);font:9px ui-monospace,monospace;text-decoration:none;padding:8px}
.repository-open-link:hover{color:var(--danai-accent)}
@media(max-width:760px){.provider-connections-grid{grid-template-columns:1fr}.provider-connection{align-items:flex-start;flex-direction:column}.provider-actions{justify-content:flex-start}}


"##;
