const views = ["overview","tasks","repository","approvals","verification","audit"];
const titles = {overview:["Good afternoon.","A clear view of your agent's work, decisions, and evidence."],tasks:["Tasks","Track the lifecycle of every engineering request."],repository:["Repository intelligence","Inspect codebases and build bounded, traceable context."],approvals:["Approvals","Review consequential actions before they are allowed to run."],verification:["Verification","Inspect machine-observable checks and their evidence."],audit:["Audit log","Review the integrity trail of task and policy events."]};
const $ = (s,root=document)=>root.querySelector(s);
const $$ = (s,root=document)=>Array.from(root.querySelectorAll(s));
let toastTimer;
function toast(message){const node=$("#toast");node.textContent=message;node.classList.add("show");clearTimeout(toastTimer);toastTimer=setTimeout(()=>node.classList.remove("show"),2600)}
function navigate(view){if(!views.includes(view))return;views.forEach(v=>$("#view-"+v).classList.toggle("hidden",v!==view));$$(".nav-item").forEach(b=>b.classList.toggle("active",b.dataset.view===view));$("#breadcrumbCurrent").textContent=view.charAt(0).toUpperCase()+view.slice(1);$("#pageTitle").textContent=titles[view][0];$("#pageSubtitle").textContent=titles[view][1];}
$$(".nav-item").forEach(b=>b.addEventListener("click",()=>navigate(b.dataset.view)));
$$("[data-go]").forEach(b=>b.addEventListener("click",()=>navigate(b.dataset.go)));
$("#dismissBanner").addEventListener("click",()=>$(".demo-banner").remove());
$("#newTaskButton").addEventListener("click",()=>$("#taskDialog").showModal());
$("#newTaskForm").addEventListener("submit",e=>{e.preventDefault();const desc=$("#taskDescription").value.trim();if(!desc)return;$("#taskDialog").close();toast("Demo task created locally — no backend was called.");$("#taskDescription").value="";navigate("tasks")});
$$(".filter-tab").forEach(button=>button.addEventListener("click",()=>{ $$(".filter-tab").forEach(b=>b.classList.toggle("selected",b===button));let count=0;$$("tr[data-status]").forEach(row=>{const show=button.dataset.filter==="all"||row.dataset.status===button.dataset.filter;row.classList.toggle("hidden",!show);if(show)count++});$("#taskEmpty").classList.toggle("hidden",count!==0)}));
$("#approveApproval").addEventListener("click",()=>{toast("Preview only: approval was not sent to a policy engine.");$("#approveApproval").disabled=true;$("#approveApproval").textContent="Preview approved";$("#approveApproval").classList.add("secondary-button");$("#approveApproval").classList.remove("primary-button")});
$("#rejectApproval").addEventListener("click",()=>toast("Preview only: rejection was not sent to a policy engine."));
$("#inspectRepo").addEventListener("click",()=>toast("Repository inspection is not connected in this preview."));
$("#verifyAudit").addEventListener("click",()=>{const node=$("#auditResult");node.textContent="Demo data only — no local audit log was read or verified.";node.classList.remove("hidden")});
$("#searchButton").addEventListener("click",()=>toast("Workspace search will be available through the host integration."));
$("#notificationButton").addEventListener("click",()=>toast("No live notifications in preview mode."));
$("#helpButton").addEventListener("click",()=>toast("See the DANAI repository README and architecture docs."));
$("#profileButton").addEventListener("click",()=>toast("Workspace profile settings are not connected."));
$("#taskSort").addEventListener("click",()=>toast("Tasks are shown in sample updated order."));
document.addEventListener("keydown",e=>{if((e.metaKey||e.ctrlKey)&&["1","2","3","4","5","6"].includes(e.key)){e.preventDefault();navigate(views[Number(e.key)-1])}});
