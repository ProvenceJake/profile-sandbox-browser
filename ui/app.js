"use strict";
const $ = (id) => document.getElementById(id);
const escapeHtml = (value) =>
  String(value ?? "").replace(
    /[&<>"']/g,
    (c) =>
      ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" })[
        c
      ],
  );
const e = escapeHtml;
const invoke = (op, payload = {}) =>
  window.__TAURI__.core.invoke("operate", { op, payload });
const states = {
  Running: "运行中",
  Stopped: "已停止",
  Error: "需处理",
  Paused: "已断网",
};
const nodesById = new Map();
const nodesBySource = new Map();
const profilesById = new Map();
const sourcesById = new Map();
let state,
  view = "profiles",
  activity = "launches",
  busy = false,
  filter = "",
  profileScope = "all",
  submitAction,
  cancelAction;
const recordTime = new Intl.DateTimeFormat("zh-CN", {
  month: "short", day: "numeric", hour: "2-digit", minute: "2-digit",
});
const time = (epoch) => epoch ? recordTime.format(epoch * 1000) : "—";
const historyActions = new Set(["profileHistory", "reloadHistory", "launches", "metrics", "events"]);

function setBusy(value) {
  busy = value;
  for (const control of document.querySelectorAll("main button[data-action]")) {
    if (!historyActions.has(control.dataset.action)) control.disabled = value;
  }
}
function button(action, label, id = "", cls = "") {
  const disabled = busy && !historyActions.has(action) ? " disabled" : "";
  return `<button type="button" data-action="${e(action)}" data-id="${e(id)}" class="${e(cls)}"${disabled}>${e(label)}</button>`;
}
function input(key, label, value = "", type = "text", extra = "") {
  return (
    "<label>" +
    e(label) +
    '<input name="' +
    key +
    '" type="' +
    type +
    '" value="' +
    e(value) +
    '" ' +
    extra +
    "></label>"
  );
}
function options(rows, id) {
  return rows
    .map(
      (x) =>
        '<option value="' +
        e(x.id) +
        '" ' +
        (x.id === id ? "selected" : "") +
        ">" +
        e(x.name) +
        "</option>",
    )
    .join("");
}
function nodeOptions(id) {
  return options(
    state.nodes.map((n) => ({
      id: n.id,
      name: n.name + " · " + (sourcesById.get(n.source)?.name || ""),
    })),
    id,
  );
}
function notice(text = "", bad = false) {
  $("notice").textContent = text;
  $("notice").hidden = !text;
  $("notice").classList.toggle("bad", bad);
}
function closeModal() {
  $("dialog").close();
  // Discard credentials, imported YAML, file handles, and callbacks together.
  $("form").reset();
  $("fields").replaceChildren();
  $("formError").textContent = "";
  submitAction = cancelAction = null;
}
function modal(title, fields, submit, fn, cancelFn) {
  if ($("dialog").open) closeModal();
  $("dialogTitle").textContent = title;
  $("fields").innerHTML = fields;
  $("submit").textContent = submit;
  $("submit").disabled = false;
  $("formError").hidden = true;
  submitAction = fn;
  cancelAction = cancelFn;
  $("dialog").showModal();
}
async function cancelModal() {
  if (busy) return;
  const fn = cancelAction;
  closeModal();
  if (!fn) return;
  setBusy(true);
  try {
    await fn();
  } catch (err) {
    notice(String(err), true);
  } finally {
    setBusy(false);
    refreshIfIdle();
  }
}
$("cancel").onclick = cancelModal;
$("dismiss").onclick = cancelModal;
$("dialog").oncancel = (ev) => {
  ev.preventDefault();
  cancelModal();
};
$("form").onsubmit = async (ev) => {
  ev.preventDefault();
  if (busy || $("submit").disabled || !submitAction) return;
  const fn = submitAction;
  setBusy(true);
  const label = $("submit").textContent;
  const hint = $("prepareHint");
  const help = hint?.textContent;
  $("submit").textContent = "处理中…";
  $("dismiss").disabled = $("cancel").disabled = true;
  $("fields").inert = true;
  $("submit").disabled = true;
  $("formError").hidden = true;
  try {
    const after = await fn(Object.fromEntries(new FormData(ev.target)));
    closeModal();
    if (typeof after === "function") after();
    await sync();
  } catch (err) {
    $("formError").textContent = String(err);
    $("formError").hidden = false;
  } finally {
    setBusy(false);
    if (fn === submitAction) $("submit").textContent = label;
    if (hint?.isConnected) hint.textContent = help;
    $("dismiss").disabled = $("cancel").disabled = false;
    $("fields").inert = false;
    refreshIfIdle();
    $("submit").disabled = false;
  }
};
let historyProfile = "", historyData = null, historyError = "";
let historyRequest = 0;
let historyLoading = false;
let snapshotTask = null;
let pendingUpdate = false;
let pendingMetrics = null;
let refreshScheduled = false;

async function loadHistory(reset = false) {
  const request = ++historyRequest;
  historyLoading = true;
  if (reset) {
    historyData = null;
    historyError = "";
    draw();
  }
  try {
    const data = activity === "metrics"
      ? await invoke("metrics", { id: historyProfile })
      : await invoke("history", { kind: activity, id: historyProfile });
    if (request !== historyRequest || view !== "history") return;
    historyData = data;
    historyError = "";
  } catch (err) {
    if (request !== historyRequest || view !== "history") return;
    historyError = String(err);
  } finally {
    if (request === historyRequest) {
      historyLoading = false;
      refreshIfIdle();
    }
  }
  draw();
}

async function readSnapshot() {
  state = await invoke("snapshot", { includeHistory: false });
  profilesById.clear();
  for (const profile of state.profiles) profilesById.set(profile.id, profile);
  sourcesById.clear();
  nodesBySource.clear();
  for (const source of state.sources) {
    sourcesById.set(source.id, source);
    nodesBySource.set(source.id, []);
  }
  nodesById.clear();
  for (const node of state.nodes) {
    nodesById.set(node.id, node);
    nodesBySource.get(node.source)?.push(node);
  }
  const removed = historyProfile && !profilesById.has(historyProfile);
  if (removed) historyProfile = "";
  if (view === "history") await loadHistory(Boolean(removed));
  else draw();
}

async function sync() {
  // A mutation that finished during a background read needs a newer snapshot.
  if (snapshotTask) await snapshotTask;
  pendingUpdate = false;
  pendingMetrics = null;
  snapshotTask = readSnapshot().catch((err) => notice(String(err), true));
  try {
    await snapshotTask;
  } finally {
    snapshotTask = null;
    refreshIfIdle();
  }
}

function formatMetrics(metrics) {
  const tabs = metrics.tabs == null ? "" : " · " + metrics.tabs + " 个标签页";
  return Math.round(metrics.memory) + " MB · CPU " + metrics.cpu.toFixed(1) + "%" + tabs;
}

function updateMetrics(samples) {
  for (const [id, metrics] of Object.entries(samples)) {
    const profile = profilesById.get(id);
    if (profile?.metrics) profile.metrics = metrics;
  }
  if (view === "profiles") {
    for (const el of document.querySelectorAll(".profile-metrics")) {
      const metrics = samples[el.dataset.profile];
      if (!metrics) continue;
      const label = formatMetrics(metrics);
      if (el.textContent !== label) el.textContent = label;
    }
  } else if (view === "history" && activity === "metrics") {
    if (!historyProfile || samples[historyProfile]) loadHistory();
  }
}
function empty(title, description, action, label) {
  return (
    '<div class="empty"><img src="icon.png" alt=""><h3>' +
    e(title) +
    "</h3><p>" +
    e(description) +
    "</p>" +
    (action ? button(action, label, "", "primary") : "") +
    "</div>"
  );
}
const info = (label, value) =>
  '<div><small class="detail">' + e(label) + "</small>" + e(value) + "</div>";
function profileCards() {
  const words = filter.trim().toLowerCase().split(/\s+/).filter(Boolean);
  const items = state.profiles.filter((p) => {
    if (profileScope === "running" && p.state !== "Running") return false;
    if (profileScope === "attention" && !["Paused", "Error"].includes(p.state)) return false;
    if (!words.length) return true;
    const zone = !p.auto || p.ip ? p.env.zone : "";
    const fields = [p.name, p.ip, zone, nodesById.get(p.node)?.name]
      .filter(Boolean).map((field) => field.toLowerCase());
    return words.every((word) => fields.some((field) => field.includes(word)));
  });
  if (!items.length) {
    if (words.length) return empty("没有匹配的配置文件", "试试其他名称、出口 IP、时区或节点。");
    if (profileScope === "attention") return empty("没有待处理的配置文件", "已断网或出错的配置会显示在这里。");
    return empty("没有运行中的配置", "启动后可在这里查看出口和资源占用。");
  }
  return items.map((p) => {
    const live = p.state === "Running";
    const active = live || p.state === "Paused";
    const node = nodesById.get(p.node);
    const ipLabel = p.ip && !live ? "上次出口 IP" : "出口 IP";
    const zone = p.auto && !p.ip ? "" : p.env.zone;
    const zoneLabel = p.auto && p.ip && !live ? "上次出口时区" : "时区";
    const extra = [
      active
        ? button("switch", p.state === "Paused" ? "重新校验" : "切换节点", p.id)
        : button("edit", "编辑", p.id),
      button("profileHistory", "查看运行记录", p.id),
      button("clone", "复制配置", p.id),
      active ? "" : button("delete", "移入回收目录", p.id, "danger"),
    ].join("");
    const status = `<span class="pill ${e(p.state)}">${e(states[p.state])}</span>`;
    return `<article class="profile-row">
      <div class="cardhead">
        <div class="identity">
          <div class="avatar" aria-hidden="true">${e(Array.from(p.name)[0])}</div>
          <div><div class="identity-title"><h3>${e(p.name)}</h3>${status}</div>
            <small>${e(node?.name || "绑定节点已移除")}${zone && p.env.locale ? " · " + e(p.env.locale) : ""}</small></div>
        </div>
        <div class="profile-controls">
          ${active ? button("stop", "停止", p.id, "stop-profile") : button("start", "启动", p.id, "launch")}
          <details class="more" name="profile-actions" data-profile="${e(p.id)}"><summary aria-label="${e(p.name)}的更多操作">更多操作</summary><div class="rowactions">${extra}</div></details>
        </div>
      </div>
      <dl class="network-fields">
        <div><dt>${ipLabel}</dt><dd${p.ip ? "" : ' class="pending"'}>${p.ip ? e(p.ip).replaceAll(":", ":<wbr>") : "待启动校验"}</dd></div>
        <div><dt>${zoneLabel}</dt><dd${zone ? "" : ' class="pending"'}>${e(zone || "待出口校验")}</dd></div>
      </dl>
      ${p.metrics ? '<small class="profile-metrics" data-profile="' + e(p.id) + '">' + e(formatMetrics(p.metrics)) + '</small>' : ""}
      ${p.error ? '<p class="error">' + e(p.error) + "</p>" : ""}
    </article>`;
  }).join("");
}
function profilePage() {
  if (!state.profiles.length)
    return empty(
      "创建第一个配置文件",
      "每个配置文件使用自己的浏览器数据、代理节点和地区环境。",
      state.nodes.length ? "new" : "addSource",
      state.nodes.length ? "创建配置文件" : "先添加节点",
    );
  const scopes = [["all", "全部"], ["running", "运行中"], ["attention", "需处理"]].map(([key, label]) =>
    `<button type="button" data-scope="${key}" aria-pressed="${profileScope === key}">${label}</button>`
  ).join("");
  return `<div class="toolbar profile-toolbar"><div class="segments" role="group" aria-label="筛选配置文件">${scopes}</div>
    <label class="search-box"><input id="search" type="search" placeholder="名称、IP、时区或节点" aria-label="按名称、出口 IP、时区或节点搜索" aria-keyshortcuts="Meta+f" value="${e(filter)}"><kbd aria-hidden="true">⌘F</kbd></label></div>
    <div id="cards">${profileCards()}</div>`;
}
function nodesPage() {
  if (!state.sources.length)
    return empty(
      "还没有节点来源",
      "可导入 Clash / Mihomo 订阅、导入 YAML 文件，或手动填写代理节点。",
      "addSource",
      "添加节点来源",
    );
  return state.sources
    .map((s) => {
      const nodes = nodesBySource.get(s.id);
      return (
        '<article class="panel"><div class="row"><div><h3>' +
        e(s.name) +
        "</h3><small>" +
        e(s.remote ? "订阅" : "本地导入") +
        " · " +
        nodes.length +
        " 个节点 · " +
        time(s.updated) +
        '</small></div><div class="rowactions">' +
        (s.remote
          ? button("refresh", "刷新订阅", s.id)
          : button("replace", "更新节点", s.id)) +
        button("removeSource", "移除", s.id, "danger") +
        `</div></div><details data-source="${e(s.id)}"><summary>查看节点</summary><div class="scroll"></div></details></article>`
      );
    })
    .join("");
}
function expandSource(details) {
  const container = details.querySelector(".scroll");
  if (container.childElementCount) return;
  const nodes = nodesBySource.get(details.dataset.source);
  if (!nodes) return;
  const rows = nodes.map((node) =>
    `<tr><td>${e(node.name)}</td><td>${e(node.kind.toUpperCase())}</td></tr>`
  ).join("");
  container.innerHTML = '<table><thead><tr><th scope="col">节点</th><th scope="col">协议</th></tr></thead><tbody>' +
    rows + '</tbody></table>';
}
function historyPage() {
  const launch = activity === "launches";
  const tabs = [["launches", "启动记录"], ["metrics", "资源采样"], ["events", "事件"]];
  let html = '<div class="toolbar"><div class="segments" role="group" aria-label="记录类型">' +
    tabs.map(([key, label]) => `<button type="button" data-action="${key}" aria-pressed="${activity === key}">${label}</button>`).join("") +
    '</div><label class="history-filter"><span>配置文件</span><select id="historyProfile"><option value="">全部配置文件</option>' +
    options(state.profiles, historyProfile) + '</select></label></div>';
  if (historyError) return html + '<p role="alert" class="error">' + e(historyError) + '</p>';
  if (historyData === null) return html + '<p role="status" class="muted">正在读取记录…</p>';
  if (activity === "metrics") {
    const report = historyData;
    html +=
      '<div class="panel"><h3>近 30 天的启动耗时</h3><div class="details">' +
      info("已就绪的启动次数", report.n) +
      info("P50", report.n ? report.p50 + " ms" : "—") +
      info("P95", report.n ? report.p95 + " ms" : "—") +
      "</div></div>";
    if (!report.samples.length)
      return (
        html + empty("暂无资源采样", "运行中的 Profile 每 10 秒记录一次。")
      );
    return (
      html +
      '<div class="panel scroll"><table><thead><tr><th>采样时间</th><th>Profile</th><th>进程树内存</th><th>CPU</th><th>标签页</th></tr></thead><tbody>' +
      report.samples
        .map(
          (r) =>
            "<tr>" +
            [
              time(r.ts),
              profilesById.get(r.profile)?.name || "已移除",
              Math.round(r.memory_mb) + " MB",
              r.cpu.toFixed(1) + "%",
              r.tabs ?? "—",
            ]
              .map((c) => "<td>" + e(c) + "</td>")
              .join("") +
            "</tr>",
        )
        .join("") +
      "</tbody></table></div>"
    );
  }
  const rows = historyData;
  if (!rows.length)
    return (
      html + empty("暂无记录", "启动浏览器或处理节点变更后，记录会出现在这里。")
    );
  const headers = launch
    ? ["开始时间", "Profile", "出口 IP", "校验 / 就绪", "结束原因"]
    : ["时间", "Profile", "事件"];
  return (
    html +
    '<div class="panel scroll"><table><thead><tr>' +
    headers.map((x) => "<th>" + x + "</th>").join("") +
    "</tr></thead><tbody>" +
    rows
      .map((row) => {
        const name =
          profilesById.get(row.profile)?.name ||
          (row.profile ? "已移除的 Profile" : "管理器");
        const cells = launch
          ? [
              time(row.started),
              name,
              row.ip || "—",
              (row.verify_ms ?? "—") + " / " + (row.ready_ms ?? "—") + " ms",
              row.end_reason || "运行中",
            ]
          : [time(row.ts), name, row.detail];
        return (
          "<tr>" + cells.map((c) => "<td>" + e(c) + "</td>").join("") + "</tr>"
        );
      })
      .join("") +
    "</tbody></table></div>"
  );
}
function trashPanel() {
  if (!state.trash?.length) return "";
  return (
    '<div class="panel"><h3>回收目录</h3><p class="muted">浏览器数据保留 7 天，到期自动清理。</p>' +
    state.trash
      .map(
        (p) =>
          '<div class="row"><span>' +
          e(p.name) +
          "<br><small>" +
          time(p.deleted) +
          '</small></span><div class="rowactions">' +
          button("restore", "恢复", p.id) +
          button("purge", "立即清除", p.id, "danger") +
          "</div></div>",
      )
      .join("") +
    "</div>"
  );
}
function runtimePage() {
  // Paths and query parameters of custom echo services can contain API keys.
  const echoOrigin = URL.canParse(state.echo) ? new URL(state.echo).origin : "地址无效";
  return `<section class="settings-section">
    <h2>浏览器与地理位置库</h2><div class="panel">
      <div class="row"><div>Firefox<small>${e(state.firefox ? state.firefoxPath : "尚未安装")}</small></div>
        <div class="rowactions">${button("firefox", "安装并使用固定版本")}${state.managed ? button("systemFirefox", "优先使用系统 Firefox") : ""}</div></div>
      <div class="row"><div>离线城市库<small>${state.geo ? "已安装" : "待下载"} · IP Geolocation by DB-IP.com · CC BY 4.0</small></div>
        ${button("geo", state.geo ? "重新下载" : "下载城市库")}</div>
    </div></section>
    <section class="settings-section"><h2>出口校验</h2><div class="panel">
      <div class="row"><div>主回显服务<small><code>${e(echoOrigin)}</code></small></div>${button("settings", "编辑回显地址")}</div>
    </div><p class="hint">启动和切换节点时校验出口，运行中每 60 秒内复核一次。出口改变或复核失败时，此配置会断网。</p></section>
    <section class="settings-section"><h2>Firefox 网络设置</h2><div class="panel">
      <div class="row"><div>域名解析<small>由所选代理解析。已关闭 Firefox 安全 DNS 和 DNS 预取。</small></div></div>
      <div class="row"><div>WebRTC<small>启动时检查网页是否能使用 WebRTC。检查失败会阻止出网。</small></div></div>
      <div class="row"><div>后台连接<small>已关闭遥测数据上传、连通性探测和预测连接。</small></div></div>
    </div></section>
    ${trashPanel()}`;

}
function draw() {
  if (!state) return;
  const focused = document.activeElement;
  const focusedHistoryTab = focused?.closest('[aria-label="记录类型"] button')?.dataset.action;
  const names = {
    profiles: "配置文件",
    nodes: "节点与订阅",
    history: "运行记录",
    runtime: "运行时",
    about: "关于",
  };
  const running = state.profiles.filter((p) =>
    ["Running", "Paused"].includes(p.state),
  ).length;
  const desc = {
    profiles: state.profiles.length + " 个配置文件 · " + state.nodes.length + " 个代理节点",
    nodes: state.sources.length + " 个来源 · " + state.nodes.length + " 个节点",
    history: "",
    runtime: "",
    about: "",
  };
  $("title").textContent = names[view];
  $("subtitle").textContent = desc[view];
  $("subtitle").hidden = !desc[view];
  $("slotCount").textContent = running + " / 5";
  document.querySelectorAll("#slotMeter i").forEach((slot, i) => slot.classList.toggle("used", i < running));
  $("coreDot").classList.toggle("on", state.core);
  $("coreLabel").textContent = state.core ? "代理内核运行中" : "代理内核待机";
  document
    .querySelectorAll("[data-nav]")
    .forEach((b) => {
      const selected = b.dataset.nav === view;
      b.classList.toggle("active", selected);
      if (selected) b.setAttribute("aria-current", "page");
      else b.removeAttribute("aria-current");
    });
  $("actions").innerHTML =
    view === "profiles"
      ? button("new", "＋ 新建配置文件", "", "primary")
      : view === "nodes"
        ? button("addSource", "＋ 添加来源", "", "primary")
        : view === "history"
          ? button("reloadHistory", historyError ? "重试" : "刷新记录")
          : "";
  const expanded = new Set(Array.from(document.querySelectorAll(".more[open]"), (menu) => menu.dataset.profile));
  const openSources = new Set(Array.from(document.querySelectorAll("details[data-source][open]"), (item) => item.dataset.source));
  if (view === "profiles" && state.profiles.length && $("search") && document.activeElement === $("search")) {
    // Keep focus, selection and IME composition in the current search field.
    $("cards").innerHTML = profileCards();
  } else {
    $("content").innerHTML = {
      profiles: profilePage,
      nodes: nodesPage,
      history: historyPage,
      runtime: runtimePage,
      about: () => `<section class="panel"><div class="row"><strong>Profile Harbor</strong><span>版本 ${e(state.appVersion)}</span></div></section>`,
    }[view]();
  }
  document.querySelectorAll(".more").forEach((menu) => { menu.open = expanded.has(menu.dataset.profile); });
  document.querySelectorAll("details[data-source]").forEach((item) => { item.open = openSources.has(item.dataset.source); });
  if ($("historyProfile")) {
    $("historyProfile").onchange = (ev) => {
      historyProfile = ev.target.value;
      loadHistory(true);
    };
    if (focused?.id === "historyProfile") $("historyProfile").focus({ preventScroll: true });
    if (focusedHistoryTab) document.querySelector(`[data-action="${focusedHistoryTab}"]`)?.focus({ preventScroll: true });
  }
  if ($("search"))
    $("search").oninput = (ev) => {
      filter = ev.target.value;
      $("cards").innerHTML = profileCards();
    };
}
const languageNames = new Intl.DisplayNames(["zh-CN"], { type: "language" });
const localePresets = [
  "zh-CN", "zh-HK", "zh-TW", "en-GB", "en-US", "en-CA", "en-AU", "en-SG",
  "ja-JP", "ko-KR", "de-DE", "fr-FR", "fr-CA", "es-ES", "it-IT", "pt-BR",
].map((id) => ({ id, name: languageNames.of(id) + " · " + id }));
const zonePresets = [
  ["Europe/London", "伦敦"], ["Asia/Shanghai", "北京、上海"], ["Asia/Hong_Kong", "香港"],
  ["Asia/Taipei", "台北"], ["Asia/Tokyo", "东京"], ["Asia/Seoul", "首尔"],
  ["Asia/Singapore", "新加坡"], ["America/New_York", "纽约"], ["America/Chicago", "芝加哥"],
  ["America/Denver", "丹佛"], ["America/Los_Angeles", "洛杉矶"], ["America/Toronto", "多伦多"],
  ["Europe/Paris", "巴黎"], ["Europe/Berlin", "柏林"], ["Australia/Sydney", "悉尼"],
  ["UTC", "协调世界时"],
].map(([id, city]) => ({ id, name: city + " · " + id }));
function environmentPicker(key, label, rows, value) {
  const selected = rows.some((row) => row.id === value) ? value : "";
  return '<label>' + label + '<select name="' + key + 'Choice">' +
    options([...rows, { id: "", name: "自定义…" }], selected) + '</select></label>' +
    input(key, "自定义" + label, value, "text", 'spellcheck="false"');
}
function selectedEnvironment(form) {
  const read = (key) => form[key + "Choice"] || form[key]?.trim() || "";
  const zone = read("zone"), tag = read("locale");
  let locale;
  try {
    [locale] = Intl.getCanonicalLocales(tag);
    if (!locale || !Intl.DateTimeFormat.supportedLocalesOf([locale]).length) throw Error();
  } catch {
    throw Error("请输入有效且受支持的语言标签，例如 en-GB。");
  }
  try {
    const date = new Intl.DateTimeFormat(locale, {
      timeZone: zone, dateStyle: "full", timeStyle: "short",
    });
    return { zone, locale, preview: date.format(new Date()) };
  } catch {
    throw Error("请输入有效的城市时区，例如 Europe/London。");
  }
}
function editProfile(p) {
  if (!state.nodes.length) {
    notice("先添加一个代理节点，然后就可以创建 Profile。");
    view = "nodes";
    draw();
    sourceForm();
    return;
  }
  const env = p?.env || {
    zone: "Asia/Shanghai",
    locale: "zh-CN",
    lat: 31.23,
    lng: 121.47,
  };
  modal(
    p ? "编辑配置文件" : "新建配置文件",
    input("name", "名称", p?.name, "text", 'required maxlength="100"') +
      input("expectedIp", "固定出口 IP（选填）", p?.expectedIp || "") +
      '<label>绑定节点<select name="node">' +
      nodeOptions(p?.node) +
      '</select></label><label>地区环境<select name="mode" id="mode"><option value="auto">根据出口自动推导</option><option value="manual">手动设置</option></select></label><fieldset id="manual" aria-label="手动地区设置"><div class="pair">' +
      '<div>' + environmentPicker("locale", "语言", localePresets, env.locale) + '</div><div>' +
      environmentPicker("zone", "时区", zonePresets, env.zone) +
      '</div></div><p id="localPreview" class="hint" role="status"></p><div class="pair">' +
      input("lat", "纬度", env.lat, "number", 'step="any" min="-90" max="90"') +
      input(
        "lng",
        "经度",
        env.lng,
        "number",
        'step="any" min="-180" max="180"',
      ) +
      '</div></fieldset><p class="hint" id="prepareHint" role="status"></p>',
    p ? "保存" : "创建并准备",
    async (d) => {
      const selected = d.mode === "manual" ? selectedEnvironment(d) : env;
      const result = await invoke("save", {
        id: p?.id || "",
        ...(p ? {} : { prepare: true }),
        name: d.name,
        node: d.node,
        expectedIp: d.expectedIp.trim(),
        auto: d.mode === "auto",
        env: {
          zone: selected.zone,
          locale: selected.locale,
          lat: Number(d.lat),
          lng: Number(d.lng),
        },
      });
      if (p) {
        notice("配置已保存，下次启动时会自动检查语言包。");
      } else if (result.prepared === true) {
        notice("配置已保存，Firefox 语言环境已准备好。启动时会再次校验。");
      } else {
        const reason = result.warning ? "\n" + result.warning : "";
        notice("配置已保存，语言环境尚未准备好。启动时会自动重试。" + reason, true);
      }
    },
  );
  $("mode").value = p?.auto === false ? "manual" : "auto";
  const change = () => {
    $("manual").hidden = $("mode").value === "auto";
    $("manual").disabled = $("manual").hidden;
    const hints = [
      p ? "下次启动时会按需安装并校验 Firefox 语言包。"
        : "创建时通过所选节点检查出口，按需安装并校验 Firefox 语言包，不打开浏览器窗口。",
    ];
    if ($("manual").hidden) {
      if (p?.auto && p.ip) hints.push("最近一次出口校验 · " + env.locale + " · " + env.zone);
      else if (!state.geo) hints.push("首次使用时会下载并校验离线城市库。");
    }
    $("prepareHint").textContent = hints.join(" ");
  };
  const form = $("form");
  const preview = () => {
    for (const key of ["locale", "zone"]) {
      const custom = form.elements[key];
      custom.disabled = Boolean(form.elements[key + "Choice"].value);
      custom.closest("label").hidden = custom.disabled;
    }
    if ($("manual").hidden) return;
    try {
      const result = selectedEnvironment(Object.fromEntries(new FormData(form)));
      $("localPreview").textContent = "当地时间预览 · " + result.preview;
    } catch (err) {
      $("localPreview").textContent = err.message;
    }
  };
  $("manual").oninput = (ev) => {
    if (ev.target.name !== "lat" && ev.target.name !== "lng") preview();
  };
  $("mode").onchange = () => { change(); preview(); };
  change();
  preview();
}
function sourceForm(existing) {
  const modes = existing ? "" : '<option value="url">订阅 URL</option>';
  modal(
    existing ? "更新节点来源" : "添加节点来源",
    input(
      "name",
      "来源名称",
      existing?.name,
      "text",
      'required maxlength="100"',
    ) +
      '<label>导入方式<select id="sourceMode" name="mode"><option value="manual">手动节点</option>' +
      modes +
      '<option value="yaml">Clash / Mihomo YAML</option></select></label><div id="sourceFields"></div>',
    "保存来源",
    async (d) => {
      let yaml = d.yaml || "";
      if (d.mode === "manual") {
        const n = {
          name: d.nodeName || d.name,
          type: d.protocol,
          server: d.host.trim(),
          port: Number(d.port),
        };
        if (d.user) n.username = d.user;
        if (d.password) n.password = d.password;
        if (d.tls) n.tls = true;
        yaml = JSON.stringify(n);
      }
      await invoke("source", {
        id: existing?.id || "",
        name: d.name,
        url: d.mode === "url" ? d.url : "",
        yaml,
      });
      notice("节点来源已保存。");
    },
  );
  function change() {
    const mode = $("sourceMode").value;
    $("submit").disabled = false;
    $("formError").textContent = "";
    $("formError").hidden = true;
    $("sourceFields").innerHTML =
      mode === "url"
        ? input(
            "url",
            "订阅地址",
            "",
            "url",
            'required autocomplete="off" placeholder="https://…"',
          )
        : mode === "yaml"
          ? '<label>从文件读取<input id="yamlFile" type="file" accept=".yaml,.yml,.json,text/plain"></label><label>节点配置<textarea name="yaml" id="yaml" rows="8" required spellcheck="false" placeholder="proxies:"></textarea></label>'
          : input("nodeName", "节点名称（可与来源同名）") +
            '<div class="pair"><label>协议<select name="protocol"><option value="http">HTTP / HTTPS</option><option value="socks5">SOCKS5</option></select></label>' +
            input(
              "port",
              "端口",
              "8080",
              "number",
              'required min="1" max="65535"',
            ) +
            "</div>" +
            input("host", "服务器", "", "text", "required") +
            '<div class="pair">' +
            input("user", "用户名（可选）", "", "text", 'autocomplete="off"') +
            input(
              "password",
              "密码（可选）",
              "",
              "password",
              'autocomplete="new-password"',
            ) +
            '</div><label><span><input type="checkbox" name="tls" class="check"> 使用 TLS 连接代理</span></label>';
    if ($("yamlFile")) $("yamlFile").onchange = readYamlFile;
  }
  if (existing) $("sourceMode").value = "yaml";
  $("sourceMode").onchange = change;
  change();
}
async function readYamlFile(ev) {
  const input = ev.target;
  const file = input.files[0];
  const yaml = $("yaml");
  // A selection can be superseded or its dialog replaced while file.text() runs.
  const isCurrent = () => input.isConnected && input.files[0] === file;
  $("formError").hidden = true;
  $("submit").disabled = true;
  yaml.readOnly = true;
  try {
    if (!file) return;
    yaml.value = "";
    if (file.size > 8 * 1024 * 1024) throw Error("请选择不超过 8 MB 的 YAML 文件。");
    const text = await file.text();
    if (isCurrent()) yaml.value = text;
  } catch (err) {
    if (isCurrent()) {
      $("formError").textContent = err.message || "读取 YAML 文件失败。";
      $("formError").hidden = false;
    }
  } finally {
    if (isCurrent()) {
      $("submit").disabled = false;
      yaml.readOnly = false;
    }
  }
}
function regionDialog(r, op, payload) {
  modal(
    "出口地区已变化",
    "<p>上次出口为 " +
      e(r.previous + " · " + r.previousZone) +
      "，本次为 " +
      e([r.country, r.newLocale, r.newZone].filter(Boolean).join(" · ")) +
      "（" +
      e(r.ip) +
      '）。</p><label>地区环境<select name="decision"><option value="update">使用出口环境</option><option value="keep">保留原环境并转为手动</option></select></label>' +
      '<p id="prepareHint" class="hint" role="status">确认后会再次校验。' +
      (op === "switch" ? "语言或时区改变时会重启此配置的 Firefox。" : "") + "</p>",
    "确认并继续",
    async (d) => {
      const again = await invoke(op, {
        ...payload,
        decision: d.decision,
        confirmed: r.confirmed,
      });
      return again.confirm
        ? () => regionDialog(again, op, payload)
        : () => notice("出口已重新校验。");
    },
    async () => {
      if (op === "switch") await invoke("stop", { id: payload.id });
      await sync();
      notice("已取消此次校验。");
    },
  );
}
async function run(op, payload, msg) {
  setBusy(true);
  notice(msg + "…");
  try {
    const res = await invoke(op, payload);
    await sync();
    if (res.confirm) {
      notice("出口地区变更，等待确认。");
      regionDialog(res, op, payload);
    } else notice("已完成。");
  } catch (err) {
    notice(String(err), true);
    await sync();
  } finally {
    setBusy(false);
    refreshIfIdle();
  }
}
document.addEventListener("keydown", (ev) => {
  if (ev.metaKey && !ev.altKey && !ev.ctrlKey && !ev.shiftKey && ev.key.toLowerCase() === "f" && $("search") && !$("dialog").open) {
    ev.preventDefault();
    $("search").focus();
    $("search").select();
    return;
  }
  if (ev.key !== "Escape") return;
  const menu = document.querySelector(".more[open]");
  if (menu) {
    menu.open = false;
    menu.querySelector("summary").focus();
    ev.preventDefault();
  }
});
document.addEventListener("click", async (ev) => {
  const b = ev.target.closest("button");
  const menu = document.querySelector(".more[open]");
  if (menu && (b || !menu.contains(ev.target))) menu.open = false;
  if (!b || $("dialog").open) return;
  if (b.dataset.nav) {
    view = b.dataset.nav;
    if (!busy) notice();
    if (view === "history") await loadHistory(true);
    else {
      historyData = null;
      draw();
    }
    return;
  }
  if (b.dataset.scope) {
    profileScope = b.dataset.scope;
    document.querySelectorAll("[data-scope]").forEach((item) => item.setAttribute("aria-pressed", String(item === b)));
    $("cards").innerHTML = profileCards();
    return;
  }
  const a = b.dataset.action,
    id = b.dataset.id;
  if (!a || !state || (busy && !historyActions.has(a))) return;
  const p = profilesById.get(id),
    s = sourcesById.get(id);
  if (a === "new" || a === "edit") return editProfile(p);
  if (a === "addSource" || a === "replace") return sourceForm(s);
  if (a === "profileHistory") {
    historyProfile = id;
    activity = "launches";
    view = "history";
    if (!busy) notice();
    await loadHistory(true);
    return;
  }
  if (a === "reloadHistory" || ["launches", "metrics", "events"].includes(a)) {
    if (a !== "reloadHistory") activity = a;
    await loadHistory(true);
    return;
  }
  if (a === "switch")
    return modal(
      "切换代理节点",
      '<label>新的节点<select name="node">' +
        nodeOptions(p.node) +
        '</select></label><p id="prepareHint" class="hint" role="status">切换时会断开旧连接，按需安装 Firefox 语言包。出口、语言和时区校验通过后恢复访问。</p>',
      "切换并校验",
      async (d) => {
        const payload = { id, node: d.node };
        const res = await invoke("switch", payload);
        return res.confirm
          ? () => regionDialog(res, "switch", payload)
          : () => notice("节点已切换并通过校验。");
      },
    );
  if (a === "delete" || a === "removeSource")
    return modal(
      a === "delete" ? "移入回收目录" : "移除节点来源",
      "<p>" +
        e(
          a === "delete"
            ? "「" + p.name + "」的浏览器数据将保留 7 天。"
            : "「" + s.name + "」的节点将被移除，使用这些节点的会话将停止。",
        ) +
        "</p>",
      "确认移除",
      async () => {
        await invoke(a, { id });
      },
    );
  if (a === "purge")
    return modal(
      "永久清除浏览器数据",
      "<p>此操作会删除所选 Profile 的本地浏览器数据，清除后无法恢复。</p>",
      "永久清除",
      async () => {
        await invoke("purge", { id });
      },
    );
  if (a === "settings")
    return modal(
      "出口回显地址",
      input("echo", "主服务", state.echo, "url", "required") +
        input("fallback", "备用服务（可留空）", state.fallback, "url"),
      "保存",
      async (d) => {
        await invoke("settings", d);
      },
    );
  await run(
    a,
    { id },
    {
      start: "正在校验出口并准备 Firefox 语言环境",
      stop: "正在停止浏览器",
      clone: "正在复制配置",
      geo: "正在下载并校验城市库",
      firefox: "正在安装并验证 Firefox",
      refresh: "正在刷新订阅并复查受影响会话",
    }[a] || "正在处理",
  );
});
function canRefresh() {
  if (document.hidden || snapshotTask || $("dialog").open) return false;
  if (!pendingUpdate && (!pendingMetrics || (historyLoading && view === "history"))) return false;
  return !document.querySelector(".more[open]");
}
function refreshIfIdle() {
  if (refreshScheduled || !canRefresh()) return;
  refreshScheduled = true;
  requestAnimationFrame(() => {
    refreshScheduled = false;
    if (!canRefresh()) return;
    if (pendingUpdate) {
      sync();
    } else {
      const samples = pendingMetrics;
      pendingMetrics = null;
      updateMetrics(samples);
    }
  });
}
document.addEventListener("visibilitychange", refreshIfIdle);
$("dialog").addEventListener("close", refreshIfIdle);
document.addEventListener("toggle", (ev) => {
  if (ev.target.matches(".more") && !ev.target.open) refreshIfIdle();
  if (ev.target.matches("details[data-source]") && ev.target.open) expandSource(ev.target);
}, true);
(async () => {
  try {
    await window.__TAURI__.event.listen("harbor-phase", (ev) => {
      if (!busy) return;
      const phase = String(ev.payload) + "…";
      const hint = $("prepareHint");
      if (hint) hint.textContent = phase;
      else notice(phase);
    });
    await window.__TAURI__.event.listen("harbor-updated", () => {
      pendingUpdate = true;
      refreshIfIdle();
    });
    await window.__TAURI__.event.listen("harbor-metrics", (ev) => {
      pendingMetrics = ev.payload;
      refreshIfIdle();
    });
    await sync();
  } catch (err) {
    notice("管理器连接失败：" + err, true);
  }
})();
