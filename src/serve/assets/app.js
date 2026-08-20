(() => {
  "use strict";

  const tokenPath = location.pathname.match(/^\/t\/[^/]+\//);
  const base = tokenPath ? tokenPath[0] : "./";
  const coarsePointer = matchMedia("(pointer: coarse)");

  const elements = {
    capture: document.querySelector("#capture"),
    captureText: document.querySelector("#text"),
    connection: document.querySelector("#connection"),
    connectionText: document.querySelector("#connection-text"),
    refresh: document.querySelector("#refresh"),
    flash: document.querySelector("#flash"),
    filters: document.querySelector("#filters"),
    search: document.querySelector("#search"),
    surface: document.querySelector("#task-surface"),
    tree: document.querySelector("#tasks"),
    count: document.querySelector("#task-count"),
    empty: document.querySelector("#empty-state"),
    emptyMessage: document.querySelector("#empty-message"),
    pendingPanel: document.querySelector("#pending-panel"),
    inboxCount: document.querySelector("#inbox-count"),
    inbox: document.querySelector("#inbox"),
    editor: document.querySelector("#task-editor"),
    editorForm: document.querySelector("#task-form"),
    editorText: document.querySelector("#edit-text"),
    closeEditor: document.querySelector("#close-editor"),
    cancelEditor: document.querySelector("#cancel-editor"),
    indent: document.querySelector("#indent-task"),
    outdent: document.querySelector("#outdent-task"),
    deleteTask: document.querySelector("#delete-task"),
  };

  const state = {
    revision: "",
    tasks: [],
    inbox: [],
    combos: [],
    filterKind: "all",
    filterValue: "",
    queryTerms: [],
    selected: null,
    editing: null,
    composerParent: null,
    collapsed: new Set(),
    loadPromise: null,
    mutationPromise: null,
    flashTimer: null,
    snapshotSignature: "",
  };

  class ApiError extends Error {
    constructor(status, message) {
      super(message);
      this.status = status;
    }
  }

  function node(tag, className, text) {
    const element = document.createElement(tag);
    if (className) element.className = className;
    if (text !== undefined) element.textContent = text;
    return element;
  }

  function showFlash(message, kind = "ok") {
    clearTimeout(state.flashTimer);
    elements.flash.textContent = message;
    elements.flash.className = `flash show${kind === "error" ? " error" : ""}`;
    state.flashTimer = setTimeout(() => {
      elements.flash.className = "flash";
    }, 3200);
  }

  function setConnection(online) {
    elements.connection.classList.toggle("offline", !online);
    elements.connectionText.textContent = online ? "local" : "offline";
    elements.connection.setAttribute(
      "aria-label",
      online ? "Tuxedo local connection available" : "Tuxedo local connection offline",
    );
  }

  async function request(path, options = {}) {
    const init = {
      method: options.method || "GET",
      cache: "no-store",
      headers: { Accept: "application/json" },
    };
    if (options.body !== undefined) {
      init.headers["Content-Type"] = "application/json";
      init.body = JSON.stringify(options.body);
    }
    let response;
    try {
      response = await fetch(`${base}${path.replace(/^\//, "")}`, init);
    } catch (_) {
      setConnection(false);
      throw new ApiError(0, "Could not reach tuxedo on this network.");
    }
    setConnection(true);
    const type = response.headers.get("content-type") || "";
    const payload = type.includes("application/json") ? await response.json() : null;
    if (!response.ok) {
      throw new ApiError(response.status, payload && payload.error ? payload.error : `Request failed (${response.status}).`);
    }
    return payload;
  }

  function clearIndexBoundState({ closeEditor = true } = {}) {
    state.selected = null;
    state.editing = null;
    state.composerParent = null;
    state.collapsed.clear();
    if (closeEditor && elements.editor.open) elements.editor.close();
  }

  function acceptSnapshot(snapshot, { preserveIndexState = false } = {}) {
    if (!snapshot || typeof snapshot.revision !== "string" || !Array.isArray(snapshot.tasks)) {
      throw new Error("The task response was incomplete.");
    }
    const signature = JSON.stringify(snapshot);
    if (signature === state.snapshotSignature) return false;
    const revisionChanged = Boolean(state.revision) && snapshot.revision !== state.revision;
    if (revisionChanged && !preserveIndexState) clearIndexBoundState();
    state.snapshotSignature = signature;
    state.revision = snapshot.revision;
    state.tasks = snapshot.tasks;
    state.inbox = Array.isArray(snapshot.inbox) ? snapshot.inbox : [];
    state.combos = Array.isArray(snapshot.combos) ? snapshot.combos : [];
    if (state.selected !== null && !state.tasks.some((task) => task.index === state.selected)) {
      state.selected = null;
    }
    state.collapsed = new Set([...state.collapsed].filter((index) => state.tasks.some((task) => task.index === index)));
    renderAll();
    return true;
  }

  async function loadTasks({ quiet = false, force = false } = {}) {
    if (state.loadPromise) return state.loadPromise;
    if (state.mutationPromise && !force) return null;

    const operation = (async () => {
      if (!quiet) elements.refresh.classList.add("loading");
      elements.surface.setAttribute("aria-busy", "true");
      try {
        return acceptSnapshot(await request("tasks"));
      } catch (error) {
        if (!quiet) showFlash(error.message || "Could not load tasks.", "error");
        return null;
      } finally {
        elements.refresh.classList.remove("loading");
        elements.surface.setAttribute("aria-busy", "false");
      }
    })();
    state.loadPromise = operation;
    try {
      return await operation;
    } finally {
      if (state.loadPromise === operation) state.loadPromise = null;
    }
  }

  async function mutate(path, method, body, {
    success,
    closeEditor = false,
    indexBound = true,
    preserveIndexState = false,
  } = {}) {
    if (state.mutationPromise) {
      showFlash("Another change is still saving.", "error");
      return null;
    }

    if (state.loadPromise) {
      const submittedRevision = body && body.revision;
      await state.loadPromise;
      if (state.mutationPromise) {
        showFlash("Another change is still saving.", "error");
        return null;
      }
      if (submittedRevision && submittedRevision !== state.revision) {
        if (indexBound) {
          clearIndexBoundState();
          showFlash("Tasks changed while loading. Reopen the task and try again.", "error");
          return null;
        }
        body = { ...body, revision: state.revision };
      }
    }

    const operation = (async () => {
      try {
        const snapshot = await request(path, { method, body });
        if (closeEditor && elements.editor.open) elements.editor.close();
        state.composerParent = null;
        acceptSnapshot(snapshot, { preserveIndexState });
        if (success) showFlash(success);
        return snapshot;
      } catch (error) {
        if (error.status === 409) {
          clearIndexBoundState();
          const refreshed = await loadTasks({ quiet: true, force: true });
          showFlash(
            refreshed
              ? "Tasks changed elsewhere. Refreshed—reopen the task and try again."
              : "Tasks changed elsewhere. Refresh, then reopen the task and try again.",
            "error",
          );
          return null;
        }
        showFlash(error.message || "That change could not be saved.", "error");
        return null;
      }
    })();
    state.mutationPromise = operation;
    try {
      return await operation;
    } finally {
      if (state.mutationPromise === operation) state.mutationPromise = null;
    }
  }

  function activeFiltering() {
    return state.filterKind !== "all" || state.queryTerms.length > 0;
  }

  function searchableBody(raw) {
    let body = raw;
    if (/^x\s/.test(body)) {
      body = body.slice(2);
      body = body.replace(/^\d{4}-\d{2}-\d{2}\s+/, "");
    }
    body = body.replace(/^\([A-Za-z0-9]\)\s+/, "");
    return body.replace(/^\d{4}-\d{2}-\d{2}\s+/, "");
  }

  function comboMatches(task, comboId) {
    const contexts = (task.contexts || []).map((context) => String(context).toLowerCase());
    const has = (name) => contexts.includes(name.toLowerCase());
    switch (comboId) {
      case "work":
        return !has("Personal") && !has("JournalClub") && !has("Reading");
      case "paul-personal":
        return has("Paul") || has("Personal");
      case "employees":
        return contexts.length > 0 && !has("Paul") && !has("Personal") && !has("Tanishq");
      case "c-suite":
        return has("Paul") || has("Tanishq");
      case "no-context":
        return contexts.length === 0;
      default:
        return false;
    }
  }

  function taskMatches(task) {
    const raw = String(task.raw || "");
    const body = searchableBody(raw).toLocaleLowerCase();
    if (!state.queryTerms.every((term) => body.includes(term))) return false;
    if (state.filterKind === "context") {
      const wanted = state.filterValue.toLocaleLowerCase();
      return (task.contexts || []).some((context) => String(context).toLocaleLowerCase() === wanted);
    }
    if (state.filterKind === "combo") {
      return comboMatches(task, state.filterValue);
    }
    return true;
  }

  function visibilityMap() {
    const visible = state.tasks.map(() => !activeFiltering());
    const parents = state.tasks.map(() => []);
    const stack = [];
    state.tasks.forEach((task, position) => {
      const depth = Math.max(0, Number(task.depth) || 0);
      if (stack.length > depth) stack.length = depth;
      parents[position] = stack.slice();
      if (taskMatches(task)) {
        visible[position] = true;
        parents[position].forEach((parent) => { visible[parent] = true; });
      }
      stack[depth] = position;
      stack.length = depth + 1;
    });
    return { visible, parents };
  }

  function directChildProgress(position) {
    const depth = Number(state.tasks[position].depth) || 0;
    let total = 0;
    let done = 0;
    for (let cursor = position + 1; cursor < state.tasks.length; cursor += 1) {
      const candidateDepth = Number(state.tasks[cursor].depth) || 0;
      if (candidateDepth <= depth) break;
      if (candidateDepth === depth + 1) {
        total += 1;
        if (state.tasks[cursor].done) done += 1;
      }
    }
    return { total, done };
  }

  function hasChildren(position) {
    if (position + 1 >= state.tasks.length) return false;
    return (Number(state.tasks[position + 1].depth) || 0) > (Number(state.tasks[position].depth) || 0);
  }

  function visiblePreviousSiblingIndex(position) {
    const { visible, parents } = visibilityMap();
    if (!visible[position]) return null;
    const depth = Number(state.tasks[position]?.depth) || 0;
    const parent = depth > 0 ? parents[position][depth - 1] : null;
    for (let cursor = position - 1; cursor >= 0; cursor -= 1) {
      if (!visible[cursor]) continue;
      const candidateDepth = Number(state.tasks[cursor].depth) || 0;
      if (candidateDepth < depth) return null;
      if (candidateDepth === depth) {
        const candidateParent = depth > 0 ? parents[cursor][depth - 1] : null;
        return candidateParent === parent ? state.tasks[cursor].index : null;
      }
    }
    return null;
  }

  function appendTaskText(container, raw) {
    const expression = /@[A-Za-z0-9_.-]+/g;
    let cursor = 0;
    let match;
    while ((match = expression.exec(raw)) !== null) {
      if (match.index > cursor) container.append(document.createTextNode(raw.slice(cursor, match.index)));
      container.append(node("span", "context-token", match[0]));
      cursor = match.index + match[0].length;
    }
    if (cursor < raw.length) container.append(document.createTextNode(raw.slice(cursor)));
  }

  function caretOffsetAtPoint(container, x, y) {
    let pointNode = null;
    let pointOffset = 0;
    if (document.caretPositionFromPoint) {
      const point = document.caretPositionFromPoint(x, y);
      if (point) {
        pointNode = point.offsetNode;
        pointOffset = point.offset;
      }
    } else if (document.caretRangeFromPoint) {
      const point = document.caretRangeFromPoint(x, y);
      if (point) {
        pointNode = point.startContainer;
        pointOffset = point.startOffset;
      }
    }
    if (!pointNode || !container.contains(pointNode)) return container.textContent.length;
    try {
      const range = document.createRange();
      range.selectNodeContents(container);
      range.setEnd(pointNode, pointOffset);
      return range.toString().length;
    } catch (_) {
      return container.textContent.length;
    }
  }

  function selectRow(index, row) {
    state.selected = index;
    document.querySelectorAll(".task-row.selected").forEach((candidate) => {
      candidate.classList.remove("selected");
    });
    row.classList.add("selected");
  }

  function openEditor(task, caret = String(task.raw || "").length) {
    state.editing = task.index;
    elements.editorText.value = String(task.raw || "");
    elements.outdent.disabled = (Number(task.depth) || 0) === 0;
    const position = state.tasks.findIndex((candidate) => candidate.index === task.index);
    elements.indent.disabled = position < 0 || visiblePreviousSiblingIndex(position) === null;
    if (!elements.editor.open) elements.editor.showModal();
    requestAnimationFrame(() => {
      const offset = Math.max(0, Math.min(caret, elements.editorText.value.length));
      elements.editorText.focus();
      elements.editorText.setSelectionRange(offset, offset);
    });
  }

  function makeAction(label, className, title, action) {
    const button = node("button", `task-action ${className}`, label);
    button.type = "button";
    button.title = title;
    button.setAttribute("aria-label", title);
    button.addEventListener("click", (event) => {
      event.stopPropagation();
      action();
    });
    return button;
  }

  function setFormBusy(form, busy) {
    form.setAttribute("aria-busy", busy ? "true" : "false");
    [...form.elements].forEach((control) => {
      if (busy) {
        control.dataset.wasDisabled = control.disabled ? "true" : "false";
        control.disabled = true;
      } else {
        control.disabled = control.dataset.wasDisabled === "true";
        delete control.dataset.wasDisabled;
      }
    });
  }

  function makeTaskRow(task, position, progress) {
    const depth = Math.max(0, Number(task.depth) || 0);
    const row = node("li", `task-row${depth ? " nested" : ""}${task.done ? " done" : ""}${state.selected === task.index ? " selected" : ""}`);
    row.style.setProperty("--depth", depth);
    row.dataset.index = String(task.index);

    const inner = node("div", "task-row-inner");
    const children = hasChildren(position);
    const collapsible = children && !activeFiltering();
    const collapse = node("button", `collapse-button${collapsible ? "" : " placeholder"}${state.collapsed.has(task.index) ? " collapsed" : ""}`, "⌄");
    collapse.type = "button";
    collapse.tabIndex = collapsible ? 0 : -1;
    collapse.setAttribute("aria-label", state.collapsed.has(task.index) ? "Expand subtasks" : "Collapse subtasks");
    if (collapsible) {
      collapse.setAttribute("aria-expanded", state.collapsed.has(task.index) ? "false" : "true");
      collapse.addEventListener("click", (event) => {
        event.stopPropagation();
        if (state.collapsed.has(task.index)) state.collapsed.delete(task.index);
        else state.collapsed.add(task.index);
        renderTasks();
        requestAnimationFrame(() => {
          const nextRow = [...elements.tree.querySelectorAll(".task-row")]
            .find((candidate) => Number(candidate.dataset.index) === task.index);
          nextRow?.querySelector(".collapse-button")?.focus();
        });
      });
    }

    const checkLabel = node("label", "check-wrap");
    const checkbox = document.createElement("input");
    checkbox.type = "checkbox";
    checkbox.checked = Boolean(task.done);
    checkbox.setAttribute("aria-label", task.done ? "Mark task incomplete" : "Mark task complete");
    const checkMark = node("span", "check-mark");
    checkbox.addEventListener("click", (event) => event.stopPropagation());
    checkbox.addEventListener("change", async () => {
      const done = checkbox.checked;
      const maySpawnRecurrence = done && !task.done && /(?:^|\s)rec:\S+/.test(String(task.raw || ""));
      checkbox.disabled = true;
      const snapshot = await mutate(`tasks/${task.index}/completion`, "PATCH", {
        revision: state.revision,
        done,
      }, {
        success: done ? "Task completed." : "Task reopened.",
        preserveIndexState: !maySpawnRecurrence,
      });
      if (!snapshot) {
        checkbox.checked = !done;
        checkbox.disabled = false;
      }
    });
    checkLabel.append(checkbox, checkMark);

    const main = node("div", "task-main");
    const textButton = node("button", "task-text-button");
    textButton.type = "button";
    if (depth > 8) textButton.dataset.depth = String(depth);
    appendTaskText(textButton, String(task.raw || ""));
    textButton.setAttribute(
      "aria-label",
      depth ? `Edit subtask, level ${depth}: ${task.raw}` : `Edit task: ${task.raw}`,
    );
    textButton.title = coarsePointer.matches ? "Tap to edit" : "Double-click to edit";
    textButton.addEventListener("click", (event) => {
      selectRow(task.index, row);
      if (coarsePointer.matches || event.detail === 0) {
        openEditor(task, caretOffsetAtPoint(textButton, event.clientX, event.clientY));
      }
    });
    textButton.addEventListener("dblclick", (event) => {
      event.preventDefault();
      openEditor(task, caretOffsetAtPoint(textButton, event.clientX, event.clientY));
    });
    textButton.addEventListener("keydown", (event) => {
      if (event.key === "Enter") {
        event.preventDefault();
        openEditor(task);
      }
    });
    main.append(textButton);
    if (progress.total) {
      main.append(node("p", "task-progress", `${progress.done}/${progress.total} subtasks complete`));
    }

    const actions = node("div", "task-actions");
    actions.append(
      makeAction("Edit", "edit", "Edit task", () => openEditor(task)),
      makeAction("+ Subtask", "add-child", "Add subtask", () => {
        state.composerParent = task.index;
        if (state.collapsed.has(task.index)) state.collapsed.delete(task.index);
        renderTasks();
        requestAnimationFrame(() => document.querySelector(".composer-input")?.focus());
      }),
    );

    inner.append(collapse, checkLabel, main, actions);
    row.append(inner);
    row.addEventListener("click", () => selectRow(task.index, row));
    return row;
  }

  function makeComposer(parent) {
    const depth = Math.max(0, (Number(parent.depth) || 0) + 1);
    const row = node("li", `composer-row${depth ? " nested" : ""}`);
    row.style.setProperty("--depth", depth);
    const form = node("form", "composer-inner");
    form.autocomplete = "off";
    const input = node("input", "composer-input");
    input.type = "text";
    input.maxLength = 10000;
    input.required = true;
    input.placeholder = "Add a subtask…";
    input.setAttribute("aria-label", `New subtask for ${parent.raw}`);
    const cancel = node("button", "secondary-button", "Cancel");
    cancel.type = "button";
    cancel.addEventListener("click", () => {
      state.composerParent = null;
      renderTasks();
    });
    const submit = node("button", "primary-button", "Add");
    submit.type = "submit";
    form.addEventListener("submit", async (event) => {
      event.preventDefault();
      const text = input.value.trim();
      if (!text) return;
      setFormBusy(form, true);
      let snapshot = null;
      try {
        snapshot = await mutate("tasks", "POST", {
          revision: state.revision,
          text,
          parent_index: parent.index,
        }, { success: "Subtask added." });
      } finally {
        setFormBusy(form, false);
      }
      if (!snapshot) input.focus();
    });
    input.addEventListener("keydown", (event) => {
      if (event.key === "Escape") {
        event.preventDefault();
        state.composerParent = null;
        renderTasks();
      }
    });
    form.append(input, cancel, submit);
    row.append(form);
    return row;
  }

  function renderTasks() {
    const fragment = document.createDocumentFragment();
    const { visible, parents } = visibilityMap();
    const filtering = activeFiltering();
    let shown = 0;

    state.tasks.forEach((task, position) => {
      if (!visible[position]) return;
      if (!filtering && parents[position].some((parentPosition) => state.collapsed.has(state.tasks[parentPosition].index))) return;
      const progress = directChildProgress(position);
      fragment.append(makeTaskRow(task, position, progress));
      shown += 1;
      if (state.composerParent === task.index) fragment.append(makeComposer(task));
    });

    elements.tree.replaceChildren(fragment);
    elements.tree.hidden = shown === 0;
    elements.empty.hidden = shown !== 0;
    elements.emptyMessage.textContent = state.tasks.length
      ? "Try a different filter or search."
      : "Add a task above to get started.";
    elements.count.textContent = activeFiltering() ? `${shown}/${state.tasks.length}` : String(state.tasks.length);
  }

  function renderFilters() {
    const fragment = document.createDocumentFragment();
    const addChip = (label, kind, value, title) => {
      const chip = node("button", `filter-chip${state.filterKind === kind && state.filterValue === value ? " active" : ""}`, label);
      chip.type = "button";
      chip.dataset.filterKind = kind;
      chip.dataset.filterValue = value;
      chip.setAttribute("aria-pressed", state.filterKind === kind && state.filterValue === value ? "true" : "false");
      if (title) chip.title = title;
      chip.addEventListener("click", () => {
        state.filterKind = kind;
        state.filterValue = value;
        state.composerParent = null;
        renderAll();
        requestAnimationFrame(() => {
          const nextChip = [...elements.filters.querySelectorAll(".filter-chip")]
            .find((candidate) => candidate.dataset.filterKind === kind && candidate.dataset.filterValue === value);
          nextChip?.focus();
        });
      });
      fragment.append(chip);
    };

    addChip("All", "all", "");
    if (state.combos.length) {
      fragment.append(node("span", "filter-label", "Combos"));
      state.combos.forEach((combo) => addChip(combo.name, "combo", String(combo.id || ""), combo.name));
    }
    const contexts = new Map();
    state.tasks.forEach((task) => {
      (task.contexts || []).forEach((context) => {
        const name = String(context);
        contexts.set(name, (contexts.get(name) || 0) + 1);
      });
    });
    if (contexts.size) {
      fragment.append(node("span", "filter-label", "Contexts"));
      [...contexts.entries()]
        .sort((left, right) => left[0].localeCompare(right[0]))
        .forEach(([context, count]) => addChip(`@${context} · ${count}`, "context", context));
    }
    elements.filters.replaceChildren(fragment);
  }

  function renderInbox() {
    elements.pendingPanel.hidden = state.inbox.length === 0;
    elements.inboxCount.textContent = String(state.inbox.length);
    const fragment = document.createDocumentFragment();
    state.inbox.forEach((capture) => fragment.append(node("li", "", capture)));
    elements.inbox.replaceChildren(fragment);
  }

  function renderAll() {
    renderFilters();
    renderTasks();
    renderInbox();
  }

  elements.capture.addEventListener("submit", async (event) => {
    event.preventDefault();
    const text = elements.captureText.value.trim();
    if (!text || !state.revision) return;
    setFormBusy(elements.capture, true);
    let snapshot = null;
    try {
      snapshot = await mutate("tasks", "POST", {
        revision: state.revision,
        text,
        parent_index: null,
      }, {
        success: "Task added.",
        indexBound: false,
        preserveIndexState: true,
      });
    } finally {
      setFormBusy(elements.capture, false);
    }
    if (snapshot) {
      elements.capture.reset();
      elements.captureText.focus();
    }
  });

  elements.search.addEventListener("input", () => {
    state.queryTerms = elements.search.value
      .trim()
      .toLocaleLowerCase()
      .split(/\s+/)
      .filter(Boolean);
    state.composerParent = null;
    renderTasks();
  });

  elements.refresh.addEventListener("click", () => loadTasks());

  elements.closeEditor.addEventListener("click", () => elements.editor.close());
  elements.cancelEditor.addEventListener("click", () => elements.editor.close());
  elements.editor.addEventListener("close", () => { state.editing = null; });

  async function withEditorBusy(action) {
    setFormBusy(elements.editorForm, true);
    try {
      return await action();
    } finally {
      setFormBusy(elements.editorForm, false);
    }
  }

  elements.editorForm.addEventListener("submit", async (event) => {
    event.preventDefault();
    const task = state.tasks.find((candidate) => candidate.index === state.editing);
    if (!task) {
      elements.editor.close();
      return;
    }
    const text = elements.editorText.value.trim();
    if (!text) return;
    if (text === task.raw) {
      elements.editor.close();
      return;
    }
    await withEditorBusy(() => mutate(`tasks/${task.index}`, "PATCH", {
      revision: state.revision,
      text,
    }, {
      success: "Task updated.",
      closeEditor: true,
      preserveIndexState: true,
    }));
  });

  elements.indent.addEventListener("click", async () => {
    const index = state.editing;
    if (index === null) return;
    const position = state.tasks.findIndex((candidate) => candidate.index === index);
    const parentIndex = position < 0 ? null : visiblePreviousSiblingIndex(position);
    if (parentIndex === null) {
      elements.indent.disabled = true;
      showFlash("No visible previous sibling to nest under.", "error");
      return;
    }
    await withEditorBusy(() => mutate(`tasks/${index}/indent`, "POST", {
      revision: state.revision,
      parent_index: parentIndex,
    }, {
      success: "Task indented.",
      closeEditor: true,
    }));
  });

  elements.outdent.addEventListener("click", async () => {
    const index = state.editing;
    if (index === null) return;
    await withEditorBusy(() => mutate(`tasks/${index}/outdent`, "POST", { revision: state.revision }, {
      success: "Task outdented.",
      closeEditor: true,
    }));
  });

  elements.deleteTask.addEventListener("click", async () => {
    const index = state.editing;
    if (index === null) return;
    const task = state.tasks.find((candidate) => candidate.index === index);
    const position = state.tasks.findIndex((candidate) => candidate.index === index);
    const nested = position >= 0 && hasChildren(position);
    const prompt = nested
      ? "Delete this task? Its nested subtasks will be kept and promoted one level."
      : `Delete “${task ? task.raw : "this task"}”?`;
    if (!confirm(prompt)) return;
    state.selected = null;
    await withEditorBusy(() => mutate(`tasks/${index}`, "DELETE", { revision: state.revision }, {
      success: "Task deleted.",
      closeEditor: true,
    }));
  });

  document.addEventListener("keydown", (event) => {
    const target = event.target;
    const typing = target instanceof HTMLInputElement || target instanceof HTMLTextAreaElement || target instanceof HTMLSelectElement;
    if (event.key === "/" && !typing && !elements.editor.open) {
      event.preventDefault();
      elements.search.focus();
    }
  });

  document.addEventListener("visibilitychange", () => {
    if (document.visibilityState === "visible" && !elements.editor.open) loadTasks({ quiet: true });
  });

  setInterval(() => {
    if (document.visibilityState === "visible" && !elements.editor.open && state.composerParent === null) {
      loadTasks({ quiet: true });
    }
  }, 5000);

  loadTasks();
})();
