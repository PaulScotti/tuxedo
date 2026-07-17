(() => {
  "use strict";

  const base = window.location.pathname.replace(/\/$/, "");
  const $ = id => document.getElementById(id);
  const state = { revision: 0, projects: [], tasks: [], selectedProject: null, selectedNode: null };
  const DAY = 86400000;

  function flash(message, error = false) {
    const host = $("flash");
    host.replaceChildren();
    if (!message) return;
    const note = document.createElement("div");
    note.className = "flash" + (error ? " err" : "");
    note.textContent = message;
    host.appendChild(note);
    if (!error) window.setTimeout(() => host.replaceChildren(), 2600);
  }

  function request(path, options = {}) {
    return fetch(base + path, { cache: "no-store", ...options }).then(async response => {
      if (!response.ok) {
        let detail = "status " + response.status;
        try { detail = (await response.json()).error || detail; } catch (_) { /* text or empty */ }
        const error = new Error(detail);
        error.status = response.status;
        throw error;
      }
      if (response.status === 204) return null;
      return response.json();
    });
  }

  function parseIso(value) {
    const match = /^(\d{4})-(\d{2})-(\d{2})$/.exec(value || "");
    if (!match) return null;
    const date = new Date(Number(match[1]), Number(match[2]) - 1, Number(match[3]));
    return Number.isNaN(date.getTime()) ? null : date;
  }

  function iso(date) {
    const pad = value => String(value).padStart(2, "0");
    return date.getFullYear() + "-" + pad(date.getMonth() + 1) + "-" + pad(date.getDate());
  }

  function addDays(date, count) { return new Date(date.getFullYear(), date.getMonth(), date.getDate() + count); }
  function daysBetween(a, b) { return Math.round((b.getTime() - a.getTime()) / DAY); }
  function displayDate(value) {
    const date = parseIso(value);
    return date ? new Intl.DateTimeFormat(undefined, { month: "short", day: "numeric", year: "numeric" }).format(date) : "not set";
  }

  function normalizeProject(raw) {
    return {
      id: String(raw.id || raw.slug || raw.name || ""),
      name: String(raw.name || raw.id || "Untitled"),
      goal: String(raw.goal || raw.big_picture_goal || ""),
      status: String(raw.status || "active"),
      start: raw.start || raw.start_date || raw.projected_start || "",
      target: raw.target || raw.target_date || raw.projected_end || "",
      publish: Boolean(raw.publish || raw.public || raw.published),
      proposal_state: String(raw.proposal_state || "accepted"),
      lanes: Array.isArray(raw.lanes) ? raw.lanes.map((lane, index) => ({ id: String(lane.id || "lane-" + index), name: String(lane.name || lane.title || "Lane " + (index + 1)) })) : [],
      nodes: Array.isArray(raw.nodes) ? raw.nodes.map((node, index) => ({
        id: String(node.id || "node-" + index),
        title: String(node.title || node.name || "Untitled sub-task"),
        task_uid: node.task_uid || null,
        lane_id: String(node.lane_id || node.lane || "plan"),
        start: node.start || node.start_date || "",
        end: node.end || node.end_date || node.start || "",
        depends_on: Array.isArray(node.depends_on) ? node.depends_on.map(String) : [],
        status: String(node.status || "planned"),
        origin: String(node.origin || "user"),
        proposal_state: String(node.proposal_state || "accepted")
      })) : [],
      task_uids: Array.isArray(raw.task_uids) ? raw.task_uids.map(String) : []
    };
  }

  function renderTaskTokens(li, raw) {
    const match = /^(?:\(([1-9A-Z])\)\s+)?(?:(\d{4}-\d{2}-\d{2})\s+)?(.*)$/.exec(raw);
    if (!match) { li.textContent = raw; return; }
    if (match[1]) {
      const priority = document.createElement("span");
      priority.className = "prio";
      priority.textContent = "(" + match[1] + ") ";
      li.appendChild(priority);
    }
    if (match[2]) {
      const created = document.createElement("span");
      created.className = "meta";
      created.textContent = match[2] + " ";
      li.appendChild(created);
    }
    const tokens = match[3].split(/(\s+)/);
    for (const token of tokens) {
      if (!token) continue;
      if (/^uid:/.test(token)) continue;
      const className = token.startsWith("+") ? "project-token" : token.startsWith("@") ? "context-token" : /^(?:due|t|l|rec|uid):/.test(token) ? "meta" : "";
      if (!className) { li.appendChild(document.createTextNode(token)); continue; }
      const span = document.createElement("span");
      span.className = className;
      span.textContent = token;
      li.appendChild(span);
    }
  }

  function renderTaskList(list, rows, emptyText, pending = false) {
    list.replaceChildren();
    if (!rows.length) {
      const li = document.createElement("li");
      li.className = "empty";
      li.textContent = emptyText;
      list.appendChild(li);
      return;
    }
    for (const row of rows) {
      const li = document.createElement("li");
      if (pending) li.className = "pending";
      renderTaskTokens(li, typeof row === "string" ? row : row.raw || row.title || "");
      list.appendChild(li);
    }
  }

  async function refreshTasks() {
    try {
      const response = await fetch(base + "/tasks", { cache: "no-store" });
      if (!response.ok) throw new Error("status " + response.status);
      const body = await response.text();
      const [openBlock, inboxBlock] = body.split("\n--- inbox (pending) ---\n", 2);
      const open = openBlock.split("\n").filter(line => line && !line.startsWith("x "));
      const inbox = (inboxBlock || "").split("\n").filter(line => line.trim());
      state.tasks = open.map(raw => ({ raw }));
      $("count-open").textContent = String(open.length);
      $("count-inbox").textContent = String(inbox.length);
      renderTaskList($("open"), open, "no open tasks");
      renderTaskList($("inbox"), inbox, "—", true);
      renderProjectTasks();
    } catch (error) {
      flash("Task refresh failed: " + error.message, true);
    }
  }

  async function refreshProjects(keepSelection = true) {
    try {
      const payload = await request("/projects");
      state.revision = payload.revision ?? payload.version ?? 0;
      state.projects = (payload.projects || []).map(normalizeProject);
      if (!keepSelection || !state.projects.some(project => project.id === state.selectedProject)) {
        state.selectedProject = state.projects[0]?.id || null;
      }
      renderProjects();
    } catch (error) {
      if (error.status === 404) {
        state.projects = [];
        renderProjects();
        return;
      }
      flash("Project refresh failed: " + error.message, true);
    }
  }

  function selectedProject() { return state.projects.find(project => project.id === state.selectedProject) || null; }

  function configureProposalBar(bar, item, noun) {
    const stateName = item.proposal_state;
    bar.hidden = stateName === "accepted";
    if (bar.hidden) return;
    const dismissed = stateName === "dismissed";
    bar.querySelector("strong").textContent = dismissed ? "Dismissed AI " + noun : "AI-proposed " + noun;
    bar.querySelector("span").textContent = dismissed
      ? "This stays outside the accepted plan. Accept it to restore it."
      : "Review it before it becomes part of the accepted plan.";
    const dismiss = bar.querySelector('[id^="dismiss-"]');
    if (dismiss) dismiss.disabled = dismissed;
  }

  function renderProjects() {
    const list = $("projects");
    list.replaceChildren();
    $("count-projects").textContent = String(state.projects.length);
    if (!state.projects.length) {
      const empty = document.createElement("p");
      empty.className = "empty";
      empty.textContent = "No project plans yet.";
      list.appendChild(empty);
    }
    state.projects.forEach((project, index) => {
      const button = document.createElement("button");
      button.type = "button";
      button.className = "project-button";
      button.setAttribute("role", "option");
      button.setAttribute("aria-selected", project.id === state.selectedProject ? "true" : "false");
      button.dataset.projectId = project.id;
      button.dataset.proposalState = project.proposal_state;
      const dot = document.createElement("span"); dot.className = "project-dot";
      const name = document.createElement("strong"); name.textContent = project.name;
      const count = document.createElement("small"); count.textContent = String(project.nodes.length);
      button.append(dot, name, count);
      button.addEventListener("click", () => { state.selectedProject = project.id; renderProjects(); });
      button.addEventListener("keydown", event => {
        if (event.key !== "ArrowDown" && event.key !== "ArrowUp" && event.key !== "ArrowRight" && event.key !== "ArrowLeft") return;
        event.preventDefault();
        const delta = event.key === "ArrowDown" || event.key === "ArrowRight" ? 1 : -1;
        const next = (index + delta + state.projects.length) % state.projects.length;
        state.selectedProject = state.projects[next].id;
        renderProjects();
        list.querySelector(`[data-project-id="${CSS.escape(state.selectedProject)}"]`)?.focus();
      });
      list.appendChild(button);
    });
    renderProjectDetail();
  }

  function renderProjectDetail() {
    const project = selectedProject();
    $("project-empty").hidden = Boolean(project);
    $("project-content").hidden = !project;
    if (!project) return;
    $("project-name").textContent = "+" + project.name;
    $("project-status").textContent = project.status.toUpperCase();
    $("project-publish").hidden = !project.publish;
    configureProposalBar($("project-proposal-actions"), project, "project");
    $("project-goal").textContent = project.goal || "No big-picture goal written yet.";
    $("project-goal").classList.toggle("empty-copy", !project.goal);
    const horizon = $("project-horizon");
    horizon.replaceChildren();
    const start = document.createElement("span"); start.append("START "); const startValue = document.createElement("b"); startValue.textContent = displayDate(project.start); start.appendChild(startValue);
    const target = document.createElement("span"); target.append("TARGET "); const targetValue = document.createElement("b"); targetValue.textContent = displayDate(project.target); target.appendChild(targetValue);
    horizon.append(start, target);
    renderTimeline(project);
    renderProjectTasks();
  }

  function projectBounds(project) {
    const dates = [];
    [project.start, project.target].forEach(value => { const date = parseIso(value); if (date) dates.push(date); });
    project.nodes.forEach(node => [node.start, node.end].forEach(value => { const date = parseIso(value); if (date) dates.push(date); }));
    const today = new Date();
    let start = dates.length ? new Date(Math.min(...dates.map(date => date.getTime()))) : addDays(today, -7);
    let end = dates.length ? new Date(Math.max(...dates.map(date => date.getTime()))) : addDays(today, 42);
    start = addDays(start, -7);
    end = addDays(end, 10);
    if (daysBetween(start, end) < 35) end = addDays(start, 35);
    return { start, end };
  }

  function assignTracks(nodes) {
    const tracks = [];
    return [...nodes].sort((a, b) => (a.start || "").localeCompare(b.start || "")).map(node => {
      const start = parseIso(node.start)?.getTime() || 0;
      const end = parseIso(node.end)?.getTime() || start;
      let track = tracks.findIndex(lastEnd => start > lastEnd);
      if (track < 0) { track = tracks.length; tracks.push(end); } else { tracks[track] = end; }
      return { node, track };
    });
  }

  function renderTimeline(project) {
    const timeline = $("timeline");
    timeline.replaceChildren();
    const lanes = project.lanes.length ? project.lanes : [{ id: "plan", name: "Plan" }];
    const bounds = projectBounds(project);
    const spanDays = Math.max(1, daysBetween(bounds.start, bounds.end));
    const width = Math.max(760, 132 + spanDays * 7.2);
    const dayWidth = (width - 132) / spanDays;
    timeline.style.width = width + "px";
    timeline.style.setProperty("--day-width", dayWidth + "px");

    const axis = document.createElement("div"); axis.className = "timeline-axis";
    for (let date = new Date(bounds.start); date <= bounds.end; date = addDays(date, 7)) {
      const tick = document.createElement("span"); tick.className = "timeline-tick";
      tick.style.left = (daysBetween(bounds.start, date) * dayWidth) + "px";
      tick.textContent = new Intl.DateTimeFormat(undefined, { month: "short", day: "numeric" }).format(date);
      axis.appendChild(tick);
    }
    timeline.appendChild(axis);

    const layout = [];
    let top = 42;
    for (const lane of lanes) {
      const members = project.nodes.filter(node => node.lane_id === lane.id || (!project.lanes.length && node.lane_id === "plan"));
      const tracked = assignTracks(members);
      const tracks = tracked.reduce((max, item) => Math.max(max, item.track + 1), 1);
      const height = 30 + tracks * 52;
      layout.push({ lane, tracked, top, height });
      const row = document.createElement("div"); row.className = "timeline-lane"; row.style.top = top + "px"; row.style.height = height + "px";
      const label = document.createElement("span"); label.className = "timeline-lane-label"; label.textContent = lane.name;
      row.appendChild(label); timeline.appendChild(row);
      top += height;
    }
    timeline.style.height = Math.max(220, top) + "px";

    const svg = document.createElementNS("http://www.w3.org/2000/svg", "svg");
    svg.classList.add("timeline-edges"); svg.setAttribute("width", String(width)); svg.setAttribute("height", String(Math.max(220, top)));
    timeline.appendChild(svg);

    for (const lane of layout) {
      for (const item of lane.tracked) {
        const node = item.node;
        const start = parseIso(node.start) || bounds.start;
        const end = parseIso(node.end) || start;
        const left = 132 + Math.max(0, daysBetween(bounds.start, start)) * dayWidth + 4;
        const duration = Math.max(1, daysBetween(start, end) + 1);
        const nodeWidth = Math.max(106, Math.min(260, duration * dayWidth - 8));
        const button = document.createElement("button"); button.type = "button"; button.className = "timeline-node";
        button.dataset.nodeId = node.id; button.dataset.status = node.status; button.dataset.proposalState = node.proposal_state;
        button.style.left = left + "px"; button.style.top = (lane.top + 24 + item.track * 52) + "px"; button.style.width = nodeWidth + "px";
        const title = document.createElement("strong"); title.textContent = node.title;
        const date = document.createElement("small"); date.textContent = node.start ? displayDate(node.start) : "date not set";
        button.append(title, date);
        button.addEventListener("click", () => openNodeEditor(node.id));
        timeline.appendChild(button);
      }
    }
    drawDependencies(project, svg);
    if (!project.nodes.length) {
      const empty = document.createElement("p"); empty.className = "timeline-empty"; empty.textContent = "No projected sub-tasks yet."; timeline.appendChild(empty);
    }
  }

  function drawDependencies(project, svg) {
    const timeline = $("timeline");
    for (const node of project.nodes) {
      const target = timeline.querySelector(`[data-node-id="${CSS.escape(node.id)}"]`);
      if (!target) continue;
      for (const dependency of node.depends_on) {
        const source = timeline.querySelector(`[data-node-id="${CSS.escape(dependency)}"]`);
        if (!source) continue;
        const x1 = source.offsetLeft + source.offsetWidth;
        const y1 = source.offsetTop + source.offsetHeight / 2;
        const x2 = target.offsetLeft;
        const y2 = target.offsetTop + target.offsetHeight / 2;
        const bend = x1 + Math.max(18, (x2 - x1) / 2);
        const path = document.createElementNS("http://www.w3.org/2000/svg", "path");
        path.setAttribute("d", `M ${x1} ${y1} C ${bend} ${y1}, ${bend} ${y2}, ${x2} ${y2}`);
        svg.appendChild(path);
      }
    }
  }

  function taskBelongsToProject(raw, project) {
    return raw.split(/\s+/).some(token => token.toLowerCase() === ("+" + project.name).toLowerCase());
  }

  function renderProjectTasks() {
    const project = selectedProject();
    if (!project) return;
    const tasks = state.tasks.filter(task => taskBelongsToProject(task.raw, project));
    $("count-project-tasks").textContent = String(tasks.length);
    renderTaskList($("project-task-list"), tasks, "no linked tasks");
  }

  function openProjectEditor() {
    const project = selectedProject(); if (!project) return;
    $("edit-goal").value = project.goal;
    $("edit-start").value = project.start || "";
    $("edit-target").value = project.target || "";
    $("edit-publish").checked = project.publish;
    $("project-editor").showModal();
  }

  function openNodeEditor(nodeId) {
    const project = selectedProject(); if (!project) return;
    const node = project.nodes.find(item => item.id === nodeId); if (!node) return;
    state.selectedNode = nodeId;
    $("node-editor-title").textContent = "Edit sub-task";
    $("save-node").textContent = "Save sub-task";
    $("edit-node-title").value = node.title;
    $("edit-node-start").value = node.start || "";
    $("edit-node-end").value = node.end || "";
    $("edit-node-status").value = node.status;
    const laneSelect = $("edit-node-lane"); laneSelect.replaceChildren();
    const lanes = project.lanes.length ? project.lanes : [{ id: "plan", name: "Plan" }];
    lanes.forEach(lane => { const option = document.createElement("option"); option.value = lane.id; option.textContent = lane.name; laneSelect.appendChild(option); });
    laneSelect.value = node.lane_id;
    const dependencies = $("dependency-options"); dependencies.replaceChildren();
    project.nodes.filter(candidate => candidate.id !== node.id).forEach(candidate => {
      const label = document.createElement("label");
      const input = document.createElement("input"); input.type = "checkbox"; input.value = candidate.id; input.checked = node.depends_on.includes(candidate.id);
      label.append(input, document.createTextNode(candidate.title)); dependencies.appendChild(label);
    });
    $("dependency-fieldset").hidden = project.nodes.length < 2;
    configureProposalBar($("node-proposal-actions"), node, "sub-task");
    $("node-editor").showModal();
  }

  function openNewNodeEditor() {
    const project = selectedProject(); if (!project) return;
    state.selectedNode = null;
    $("node-editor-title").textContent = "Add sub-task";
    $("save-node").textContent = "Add sub-task";
    $("edit-node-title").value = "";
    $("edit-node-start").value = project.start || iso(new Date());
    $("edit-node-end").value = project.start || iso(new Date());
    $("edit-node-status").value = "planned";
    const laneSelect = $("edit-node-lane"); laneSelect.replaceChildren();
    const lanes = project.lanes.length ? project.lanes : [{ id: "plan", name: "Plan" }];
    lanes.forEach(lane => { const option = document.createElement("option"); option.value = lane.id; option.textContent = lane.name; laneSelect.appendChild(option); });
    $("dependency-options").replaceChildren();
    project.nodes.forEach(candidate => {
      const label = document.createElement("label");
      const input = document.createElement("input"); input.type = "checkbox"; input.value = candidate.id;
      label.append(input, document.createTextNode(candidate.title)); $("dependency-options").appendChild(label);
    });
    $("dependency-fieldset").hidden = project.nodes.length === 0;
    $("node-proposal-actions").hidden = true;
    $("node-editor").showModal();
    $("edit-node-title").focus();
  }

  async function patchProject() {
    const project = selectedProject(); if (!project) return;
    const patch = { revision: state.revision, goal: $("edit-goal").value.trim(), start: $("edit-start").value || null, target: $("edit-target").value || null, publish: $("edit-publish").checked };
    try {
      const payload = await request("/projects/" + encodeURIComponent(project.id), { method: "PATCH", headers: { "Content-Type": "application/json" }, body: JSON.stringify(patch) });
      if (payload?.revision !== undefined) state.revision = payload.revision;
      await refreshProjects(true); flash("Project overview saved");
    } catch (error) {
      flash(error.status === 409 ? "Project changed elsewhere; refreshed before saving." : "Save failed: " + error.message, true);
      if (error.status === 409) await refreshProjects(true);
    }
  }

  async function patchNode() {
    const project = selectedProject(); if (!project) return;
    const dependencies = Array.from($("dependency-options").querySelectorAll("input:checked"), input => input.value);
    const patch = { revision: state.revision, title: $("edit-node-title").value.trim(), lane_id: $("edit-node-lane").value, start: $("edit-node-start").value || null, end: $("edit-node-end").value || null, status: $("edit-node-status").value, depends_on: dependencies };
    try {
      const creating = !state.selectedNode;
      const path = "/projects/" + encodeURIComponent(project.id) + "/nodes" + (creating ? "" : "/" + encodeURIComponent(state.selectedNode));
      const payload = await request(path, { method: creating ? "POST" : "PATCH", headers: { "Content-Type": "application/json" }, body: JSON.stringify(patch) });
      if (payload?.revision !== undefined) state.revision = payload.revision;
      await refreshProjects(true); flash(creating ? "Sub-task added" : "Timeline updated");
    } catch (error) {
      flash(error.status === 409 ? "Timeline changed elsewhere; refreshed before saving." : "Save failed: " + error.message, true);
      if (error.status === 409) await refreshProjects(true);
    }
  }

  async function setProposalState(kind, value) {
    const project = selectedProject(); if (!project) return;
    const isNode = kind === "node";
    const node = isNode ? project.nodes.find(item => item.id === state.selectedNode) : null;
    if (isNode && !node) return;
    const payload = isNode ? {
      revision: state.revision, title: node.title, lane_id: node.lane_id, start: node.start || null, end: node.end || null,
      status: value === "accepted" && (node.status === "suggested" || node.status === "dismissed") ? "planned" : value === "dismissed" ? "dismissed" : node.status,
      depends_on: node.depends_on, proposal_state: value
    } : {
      revision: state.revision, goal: project.goal, start: project.start || null, target: project.target || null,
      publish: project.publish, proposal_state: value
    };
    const path = "/projects/" + encodeURIComponent(project.id) + (isNode ? "/nodes/" + encodeURIComponent(node.id) : "");
    try {
      await request(path, { method: "PATCH", headers: { "Content-Type": "application/json" }, body: JSON.stringify(payload) });
      if (isNode) $("node-editor").close();
      await refreshProjects(true);
      flash(value === "accepted" ? "Proposal accepted" : "Proposal dismissed");
    } catch (error) { flash("Proposal update failed: " + error.message, true); }
  }

  $("capture").addEventListener("submit", async event => {
    event.preventDefault();
    const textarea = $("text"); const text = textarea.value.trim(); if (!text) return;
    try {
      const response = await fetch(base + "/add", { method: "POST", headers: { "Content-Type": "application/x-www-form-urlencoded" }, body: new URLSearchParams({ text }) });
      if (!response.ok) throw new Error("status " + response.status);
      textarea.value = ""; flash("Task captured"); await refreshTasks();
    } catch (error) { flash("Capture failed: " + error.message, true); }
  });

  $("refresh").addEventListener("click", () => Promise.all([refreshProjects(true), refreshTasks()]));
  $("edit-project").addEventListener("click", openProjectEditor);
  $("add-node").addEventListener("click", openNewNodeEditor);
  $("accept-project").addEventListener("click", () => setProposalState("project", "accepted"));
  $("dismiss-project").addEventListener("click", () => setProposalState("project", "dismissed"));
  $("accept-node").addEventListener("click", () => setProposalState("node", "accepted"));
  $("dismiss-node").addEventListener("click", () => setProposalState("node", "dismissed"));
  $("project-form").addEventListener("submit", event => { if (event.submitter?.value === "default") { event.preventDefault(); patchProject().then(() => $("project-editor").close()); } });
  $("node-form").addEventListener("submit", event => { if (event.submitter?.value === "default") { event.preventDefault(); patchNode().then(() => $("node-editor").close()); } });
  window.addEventListener("resize", () => { const project = selectedProject(); if (project) renderTimeline(project); });

  Promise.all([refreshProjects(false), refreshTasks()]);
  window.setInterval(refreshTasks, 3000);
  window.setInterval(() => refreshProjects(true), 15000);
})();
