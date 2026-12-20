// Synthetic Tauri IPC and a deterministic animation-frame queue for tests/ui.swift.
(() => {
  const report = message => window.webkit.messageHandlers.result.postMessage(message);
  const check = (condition, message) => {
    if (!condition) throw new Error(message);
  };
  const sample = cpu => ({ memory: 123, cpu, tabs: 2 });
  const listeners = new Map();
  const frames = [];
  const nextTask = () => new Promise(resolve => setTimeout(resolve, 0));
  let hidden = false, snapshots = 0, saves = 0;
  let finishRefresh, refreshes = 0;
  const reads = [];
  const profileSaves = [], switches = [];
  const warning = "Test <b>language pack</b> unavailable";
  Object.defineProperty(document, "hidden", { get: () => hidden });
  window.requestAnimationFrame = callback => frames.push(callback);
  const snapshot = {
    profiles: [{ id: "p", name: "Test", node: "n1", state: "Running", metrics: sample(1),
      ip: "127.0.0.1", env: { zone: "UTC", locale: "en-US" } }],
    nodes: Array.from({ length: 5000 }, (_, i) => ({ id: "n" + i, source: "s", name: "<b>Test</b>", kind: "http" })),
    sources: [{ id: "s", name: "Test", remote: true }],
    echo: "https://example.invalid/private-path?key=private-value",
  };
  window.__TAURI__ = {
    event: { listen: async (name, callback) => listeners.set(name, callback) },
    core: {
      async invoke(command, { op, payload }) {
        check(command === "operate", "Unknown IPC command");
        if (op === "snapshot") {
          snapshots++;
          return structuredClone(snapshot);
        }
        if (op === "source") {
          check(JSON.parse(payload.yaml).password === "fixture", "Missing submitted test value");
          saves++;
          return { ok: true };
        }
        if (op === "save") {
          profileSaves.push(payload);
          if (payload.id) return { ok: true };
          listeners.get("harbor-phase")({ payload: "Test preparation" });
          if (payload.name === "Rejected") throw new Error("Save rejected");
          snapshot.profiles.push({ ...payload, id: "test-" + profileSaves.length, state: "Stopped" });
          return profileSaves.length === 1
            ? { ok: true, prepared: true }
            : { ok: true, prepared: false, warning };
        }
        if (op === "switch") {
          switches.push(payload);
          if (payload.confirmed) return { ok: true };
          return { confirm: true, previous: "GB", previousZone: "Europe/London", country: "SG",
            newZone: "Asia/Singapore", confirmed: "SG/Asia/Singapore", ip: "192.0.2.1" };
        }
        if (op === "refresh") {
          refreshes++;
          return new Promise(resolve => { finishRefresh = () => resolve({ ok: true }); });
        }
        if (op === "history") {
          reads.push(payload);
          return payload.kind === "events" ? [{ profile: "p", ts: 1, detail: "Test event" }] : [];
        }
        throw new Error("Unexpected operation " + op);
      },
    },
  };
  async function frame() {
    check(frames.length === 1, "Expected a single pending refresh");
    frames.shift()(performance.now());
    await nextTask();
  }
  async function run() {
    const find = selector => document.querySelector(selector);
    const click = selector => find(selector).click();
    await nextTask();
    const card = find(".profile-row");
    check(card && snapshots === 1, "Initial snapshot");
    for (let cpu = 0; cpu < 500; cpu++) {
      listeners.get("harbor-metrics")({ payload: { p: sample(cpu) } });
    }
    await frame();
    check(snapshots === 1 && card === find(".profile-row"), "Metric update rebuilt the list");
    check(card.querySelector(".profile-metrics").textContent.includes("499.0%"), "Missing last sample");

    hidden = true;
    for (let i = 0; i < 100; i++) listeners.get("harbor-updated")();
    check(!frames.length && snapshots === 1, "Hidden page scheduled work");
    hidden = false;
    document.dispatchEvent(new Event("visibilitychange"));
    await frame();
    check(snapshots === 2 && !frames.length, "Visible page must resync once");

    click('[data-nav="nodes"]');
    const details = find("details[data-source]");
    check(!details.querySelector("tr"), "Collapsed source built a node table");
    const opened = new Promise(resolve => details.addEventListener("toggle", resolve, { once: true }));
    details.open = true;
    await opened;
    check(details.querySelectorAll("tbody tr").length === 5000, "Node table is incomplete");
    check(!details.querySelector("b"), "Node label interpreted as markup");

    const form = find("#form");
    for (const action of ["cancel", "submit"]) {
      click('[data-action="addSource"]');
      const password = form.elements.password;
      form.elements.name.value = "Test";
      form.elements.host.value = "127.0.0.1";
      password.value = "fixture";
      click('[data-nav="history"]');
      check(!reads.length && password.value === "fixture" && find("#dialog").open, "Modal allowed navigation");
      click("#" + action);
      await nextTask();
      check(!password.isConnected && !password.value, "Credential field retained after " + action);
    }
    check(saves === 1, "Expected exactly one save");
    click('[data-action="addSource"]');
    const mode = find("#sourceMode");
    const select = value => {
      mode.value = value;
      mode.dispatchEvent(new Event("change"));
    };
    select("yaml");
    let finishRead;
    const delayedFile = { size: 12, text: () => new Promise(resolve => { finishRead = resolve; }) };
    const input = find("#yamlFile");
    Object.defineProperty(input, "files", { value: [delayedFile] });
    input.dispatchEvent(new Event("change"));
    check(find("#submit").disabled, "Submission enabled during a file read");
    select("manual");
    select("yaml");
    finishRead("private-data");
    await nextTask();
    check(!find("#yaml").value && !find("#submit").disabled, "Stale file crossed form modes");
    click("#cancel");

    click('[data-action="refresh"]');
    check(refreshes === 1 && find('[data-action="refresh"]').disabled, "Concurrent refresh enabled");
    listeners.get("harbor-phase")({ payload: "Test progress" });
    click('[data-nav="profiles"]');
    check(find('[data-action="stop"]').disabled && !find('[data-action="profileHistory"]').disabled,
      "Wrong buttons disabled during refresh");
    click('[data-action="new"]');
    check(!find("#dialog").open, "Mutation during refresh");
    click('[data-nav="history"]');
    await nextTask();
    click('[data-action="events"]');
    await nextTask();
    const filter = find("#historyProfile");
    filter.value = "p";
    filter.dispatchEvent(new Event("change"));
    await nextTask();
    click('[data-action="reloadHistory"]');
    await nextTask();
    check(reads.length === 4 && reads.at(-1).kind === "events" && reads.at(-1).id === "p" &&
      find("#content").textContent.includes("Test event"), "History blocked during refresh");
    check(find("#notice").textContent.includes("Test progress"), "Lost operation progress");
    finishRefresh();
    await nextTask();
    check(find("#historyProfile").value === "p" && reads.length === 5, "Refresh lost history state");
    click('[data-nav="nodes"]');
    check(!find('[data-action="refresh"]').disabled && refreshes === 1, "Mutation lock not released");
    click('[data-nav="runtime"]');
    check(!find("#content").textContent.includes("private-"), "Private echo URL displayed");

    click('[data-nav="profiles"]');
    const notice = find("#notice");
    click('[data-action="new"]');
    form.elements.name.value = "Automatic";
    form.elements.node.value = "n2";
    click("#submit");
    check(find("#prepareHint").textContent.includes("Test preparation"), "Preparation progress hidden");
    await nextTask();
    const auto = profileSaves[0];
    check(auto.auto && auto.prepare === true && auto.node === "n2" && !auto.id,
      "New profile did not request preparation on the selected node");
    check(!find("#dialog").open && !notice.classList.contains("bad") && notice.textContent.includes("已准备好"),
      "Successful preparation not reported");

    click('[data-action="new"]');
    form.elements.name.value = "Manual";
    form.elements.mode.value = "manual";
    form.elements.mode.dispatchEvent(new Event("change"));
    form.elements.localeChoice.value = "en-US";
    form.elements.zoneChoice.value = "Asia/Singapore";
    click("#submit");
    await nextTask();
    const manual = profileSaves[1];
    check(!manual.auto && manual.prepare === true && manual.env.locale === "en-US" && manual.env.zone === "Asia/Singapore",
      "Preparation changed manual environment");
    check(!find("#dialog").open && notice.classList.contains("bad") && notice.textContent.includes("已保存") &&
      notice.textContent.includes("自动重试") && notice.textContent.includes(warning) && !notice.querySelector("b") &&
      !notice.textContent.includes("已准备好"), "Failed preparation not distinguished from a failed save");
    click('[data-action="edit"][data-id="test-2"]');
    click("#submit");
    await nextTask();
    check(profileSaves[2].id === "test-2" && !("prepare" in profileSaves[2]), "Edit requested preparation");

    click('[data-action="switch"]');
    form.elements.node.value = "n3";
    click("#submit");
    await nextTask();
    check(switches.length === 1 && find("#dialog").open && form.elements.decision,
      "Node switch skipped region confirmation");
    form.elements.decision.value = "keep";
    click("#submit");
    await nextTask();
    check(!find("#dialog").open && switches[1].node === "n3" && switches[1].decision === "keep" &&
      switches[1].confirmed === "SG/Asia/Singapore", "Region decision not preserved");
    click('[data-action="new"]');
    const originalHint = find("#prepareHint").textContent;
    form.elements.name.value = "Rejected";
    click("#submit");
    await nextTask();
    check(find("#dialog").open && !find("#submit").disabled && find("#formError").textContent.includes("Save rejected") &&
      find("#prepareHint").textContent === originalHint, "Save rejection lost form state or left stale progress");
    click("#cancel");
    report("PASS incremental metrics, hidden window, lazy node table, form cleanup, slow refresh navigation and write exclusion, URL redaction, language preparation and region confirmation");
  }
  window.addEventListener("error", ev => report("FAIL " + ev.message));
  window.addEventListener("unhandledrejection", ev => report("FAIL " + ev.reason));
  window.addEventListener("load", () => run().catch(err => report("FAIL " + err.message)));
})();
