import {
  test,
  assert,
  okJson,
  failedJson,
  deferredOkJson,
  basePayloads,
  workerEvent,
  messageEvent,
  fileEvent,
  createFakeEventSourceHarness,
  createHarness,
  flushPromises,
  flushTimers,
} from "./app.smoke.shared.mjs";
import fs from "node:fs";

const indexHtml = fs.readFileSync(new URL("./index.html", import.meta.url), "utf8");
const stylesCss = fs.readFileSync(new URL("./styles.css", import.meta.url), "utf8");

function memberButton(document, name) {
  return document
    .querySelectorAll("[data-member]")
    .find((button) => button.getAttribute("data-member") === name);
}

function memberCardMarkup(document, name) {
  const markup = document.getElementById("memberList").innerHTML;
  return markup.match(new RegExp(`<button[^>]*data-member="${name}"[\\s\\S]*?<\\/button>`))?.[0] || "";
}

test("shows explicit empty states when no teams are available", async () => {
  const harness = createHarness({
    fetchImpl: async (url) => {
      if (url === "/api/teams") {
        return okJson({ teams: [] });
      }
      throw new Error(`unexpected request: ${url}`);
    },
  });

  await harness.start();

  assert.equal(harness.document.getElementById("banner").hidden, false);
  assert.equal(harness.document.getElementById("banner").textContent, "没有团队");
  assert.match(harness.document.getElementById("roomList").innerHTML, /没有团队/);
  assert.match(harness.document.getElementById("memberList").innerHTML, /没有成员/);
  assert.match(harness.document.getElementById("messageList").innerHTML, /没有消息/);
  assert.match(
    harness.document.getElementById("teamSelect").innerHTML,
    /没有团队/,
  );
});

test("restores deep link to a message detail on load", async () => {
  const payloads = basePayloads();
  const harness = createHarness({
    hash: "#message=m1",
    fetchImpl: async (url) => payloads[url] ?? failedJson(404, "Not Found"),
  });

  await harness.start();

  assert.equal(harness.document.getElementById("detailTitle").textContent, "消息 m1");
  assert.match(harness.document.getElementById("detailBody").innerHTML, /路由/);
});

test("restores deep link to lead activity on load", async () => {
  const payloads = basePayloads();
  const harness = createHarness({
    hash: "#member=lead",
    fetchImpl: async (url) => payloads[url] ?? failedJson(404, "Not Found"),
  });

  await harness.start();

  assert.equal(harness.document.getElementById("detailTitle").textContent, "进程会话 · lead");
  assert.match(
    harness.document.getElementById("detailBody").innerHTML,
    /团队状态正常/,
  );
  assert.doesNotMatch(
    harness.document.getElementById("detailBody").innerHTML,
    /团队诊断/,
  );
});


test("orders members, single-Agent output, then the flexible main chat", () => {
  const memberIndex = indexHtml.indexOf('class="sidebar left-pane"');
  const leftSplitterIndex = indexHtml.indexOf('id="leftSplitter"');
  const detailIndex = indexHtml.indexOf('id="detailPane"');
  const detailSplitterIndex = indexHtml.indexOf('id="rightSplitter"');
  const timelineIndex = indexHtml.indexOf('class="timeline-pane"');

  assert.ok(memberIndex >= 0);
  assert.ok(memberIndex < leftSplitterIndex);
  assert.ok(leftSplitterIndex < detailIndex);
  assert.ok(detailIndex < detailSplitterIndex);
  assert.ok(detailSplitterIndex < timelineIndex);

  const workspaceRule = stylesCss.match(/\.workspace\s*\{([\s\S]*?)\n\}/)?.[1] || "";
  assert.match(
    workspaceRule,
    /grid-template-columns:\s*minmax\(12rem, var\(--left-pane-width\)\)\s*6px\s*minmax\(18rem, var\(--right-pane-width\)\)\s*6px\s*minmax\(0, 1fr\)/,
  );
});

test("supports resizing panes with the separator controls", async () => {
  const payloads = basePayloads();
  const harness = createHarness({
    fetchImpl: async (url) => payloads[url] ?? failedJson(404, "Not Found"),
  });

  await harness.start();

  await harness.document.getElementById("leftSplitter").dispatch("keydown", { key: "ArrowRight" });
  await harness.document.getElementById("rightSplitter").dispatch("keydown", { key: "ArrowRight" });

  const workspaceStyle = harness.document.getElementById("workspace").style.values;
  assert.equal(workspaceStyle.get("--left-pane-width"), "276px");
  assert.equal(workspaceStyle.get("--right-pane-width"), "376px");

  await harness.document.getElementById("rightSplitter").dispatch("keydown", { key: "ArrowLeft" });
  assert.equal(workspaceStyle.get("--right-pane-width"), "360px");
});

test("dragging the middle detail splitter follows its right edge", async () => {
  const payloads = basePayloads();
  const harness = createHarness({
    fetchImpl: async (url) => payloads[url] ?? failedJson(404, "Not Found"),
  });

  await harness.start();

  const splitter = harness.document.getElementById("rightSplitter");
  await splitter.dispatch("pointerdown", { clientX: 400, pointerId: 1 });
  await harness.dispatchWindow("pointermove", { clientX: 440 });
  assert.equal(
    harness.document.getElementById("workspace").style.values.get("--right-pane-width"),
    "400px",
  );
  await harness.dispatchWindow("pointerup");

  assert.equal(
    harness.localStorage.getItem("team-mode-web-column-widths"),
    JSON.stringify({ left: null, right: 400 }),
  );
});

test("restores the persisted detail width after reload", async () => {
  const payloads = basePayloads();
  const harness = createHarness({
    localStorageValues: {
      "team-mode-web-column-widths": JSON.stringify({ left: 244, right: 412 }),
    },
    fetchImpl: async (url) => payloads[url] ?? failedJson(404, "Not Found"),
  });

  await harness.start();

  const workspaceStyle = harness.document.getElementById("workspace").style.values;
  assert.equal(workspaceStyle.get("--left-pane-width"), "244px");
  assert.equal(workspaceStyle.get("--right-pane-width"), "412px");
});

test("uses fluid CSS column widths by default", async () => {
  const payloads = basePayloads();
  const harness = createHarness({
    fetchImpl: async (url) => payloads[url] ?? failedJson(404, "Not Found"),
  });
  harness.document.getElementById("workspace").clientWidth = 1260;

  await harness.start();

  const workspaceStyle = harness.document.getElementById("workspace").style.values;
  assert.equal(workspaceStyle.get("--left-pane-width"), undefined);
  assert.equal(workspaceStyle.get("--right-pane-width"), undefined);
});

test("renders the timeline as a simple group chat", async () => {
  const payloads = basePayloads();
  const harness = createHarness({
    fetchImpl: async (url) => payloads[url] ?? failedJson(404, "Not Found"),
  });

  await harness.start();

  const messageList = harness.document.getElementById("messageList").innerHTML;
  assert.match(messageList, /chat-message/);
  assert.match(messageList, /chat-avatar/);
  assert.match(messageList, /chat-bubble/);
  assert.match(messageList, /Please review/);
  assert.match(messageList, /@alice/);
  assert.match(messageList, /Done/);
  assert.doesNotMatch(messageList, /已投递|delivered|派发|dispatch|回复|reply|1 线程/);

  assert.match(harness.document.getElementById("liveStatus").textContent, /轮询备用/);
  assert.equal(harness.document.getElementById("dashboardWorkspace").hidden, true);
  await harness.document.getElementById("dashboardViewButton").dispatch("click");
  await flushPromises();

  const dashboardRoot = harness.document.getElementById("dashboardRoot");
  assert.equal(harness.document.getElementById("workspace").hidden, true);
  assert.equal(harness.document.getElementById("dashboardWorkspace").hidden, false);
  assert.match(dashboardRoot.innerHTML, /dashboard-worker-panel/);
  assert.match(dashboardRoot.innerHTML, /backend-dev/);
  assert.match(dashboardRoot.innerHTML, /Implement dashboard polling/);
  assert.match(dashboardRoot.innerHTML, /task-progress-svg/);
  assert.match(dashboardRoot.innerHTML, /轮询备用/);

  harness.context.setDashboardMockState("loading");
  harness.context.renderDashboardShell();
  assert.match(dashboardRoot.innerHTML, /正在加载仪表盘/);
  harness.context.setDashboardMockState("error", { error: "mock dashboard failure" });
  harness.context.renderDashboardShell();
  assert.match(dashboardRoot.innerHTML, /mock dashboard failure/);
  harness.context.setDashboardMockState("ready", { data: { workers: [], agents: [] } });
  harness.context.renderDashboardShell();
  assert.match(dashboardRoot.innerHTML, /暂无仪表盘数据/);
});

test("timeline can expand truncated group messages", async () => {
  const payloads = basePayloads();
  const roomPayload = await payloads["/api/teams/demo/rooms/main?limit=200"].json();
  roomPayload.messages.push({
    id: "m-long",
    sender: "alice",
    senderKind: "member",
    kind: "reply",
    body: "This is the complete worker response with details that must remain available in the group chat.",
    bodyPreview: "This is the complete worker response...",
    createdAt: "2026-04-24T00:11:00Z",
    mentions: ["lead"],
    effectiveRecipients: ["lead"],
    deliveryStatus: "delivered",
    readCount: 0,
    ackedCount: 0,
    replyTo: "m1",
    threadId: "t1",
    threadReplyCount: 0,
  });
  payloads["/api/teams/demo/rooms/main?limit=200"] = okJson(roomPayload);
  const harness = createHarness({
    fetchImpl: async (url) => payloads[url] ?? failedJson(404, "Not Found"),
  });

  await harness.start();

  let messageList = harness.document.getElementById("messageList").innerHTML;
  assert.match(messageList, /展开全文/);
  assert.match(messageList, /This is the complete worker response\.\.\./);
  assert.doesNotMatch(messageList, /details that must remain available/);

  harness.context.state.timelineExpandedMessages.add("m-long");
  harness.context.renderTimeline();

  messageList = harness.document.getElementById("messageList").innerHTML;
  assert.match(messageList, /收起/);
  assert.match(messageList, /details that must remain available/);
});

test("timeline highlights messages that @-mention user and skips folding", async () => {
  const payloads = basePayloads();
  const roomPayload = await payloads["/api/teams/demo/rooms/main?limit=200"].json();
  const longBody =
    "Hi @user, please confirm this schema change is acceptable; full justification follows in the next paragraphs and the trailing tail must remain visible without an expand click.";
  roomPayload.messages.push({
    id: "m-at-user",
    sender: "backend-dev",
    senderKind: "member",
    kind: "discussion",
    body: longBody,
    bodyPreview: "Hi @user, please confirm this schema change is acceptable...",
    createdAt: "2026-04-24T00:12:00Z",
    mentions: ["user"],
    effectiveRecipients: ["user"],
    deliveryStatus: "delivered",
    readCount: 0,
    ackedCount: 0,
    replyTo: null,
    threadId: "t-at-user",
    threadReplyCount: 0,
  });
  payloads["/api/teams/demo/rooms/main?limit=200"] = okJson(roomPayload);
  const harness = createHarness({
    fetchImpl: async (url) => payloads[url] ?? failedJson(404, "Not Found"),
  });

  await harness.start();

  const messageList = harness.document.getElementById("messageList").innerHTML;
  assert.match(messageList, /chat-message-to-user/);
  assert.match(messageList, /chat-meta-to-you/);
  assert.match(messageList, /找你/);
  assert.match(messageList, /trailing tail must remain visible/);
  assert.doesNotMatch(messageList.match(/data-message="m-at-user"[\s\S]*?<\/article>/)[0], /展开全文/);
});

test("member list prioritizes lead and marks stale running workers idle", async () => {
  const payloads = basePayloads();
  const membersPayload = await payloads["/api/teams/demo/members"].json();
  membersPayload.members = [
    {
      name: "alice",
      kind: "member",
      roleLabel: "worker",
      status: "active",
      sessionState: "running",
      lastActivityAt: "2000-01-01T00:00:00Z",
    },
    {
      name: "lead",
      kind: "lead",
      roleLabel: "lead",
      status: "active",
      sessionState: "coordinator",
      lastActivityAt: "2026-04-24T00:10:00Z",
    },
  ];
  payloads["/api/teams/demo/members"] = okJson(membersPayload);
  const harness = createHarness({
    fetchImpl: async (url) => payloads[url] ?? failedJson(404, "Not Found"),
  });

  await harness.start();

  const memberList = harness.document.getElementById("memberList").innerHTML;
  assert.ok(memberList.indexOf("lead") < memberList.indexOf("alice"));
  assert.match(memberList, /空闲/);
});

test("session tab defaults to lead when no member is selected", async () => {
  const payloads = basePayloads();
  const harness = createHarness({
    hash: "#message=m1",
    fetchImpl: async (url) => payloads[url] ?? failedJson(404, "Not Found"),
  });

  await harness.start();
  await harness.document.getElementById("sessionTabButton").dispatch("click");
  await flushPromises();

  assert.equal(harness.context.state.selectedMemberName, "lead");
  assert.equal(harness.document.getElementById("detailTitle").textContent, "进程会话 · lead");
});

test("member cards replace recipients and Ctrl/Cmd click toggles multi-select", async () => {
  const payloads = basePayloads();
  const membersPayload = await payloads["/api/teams/demo/members"].json();
  membersPayload.members.push(
    {
      name: "bob",
      kind: "member",
      roleLabel: "worker",
      status: "active",
      sessionState: "running",
    },
    {
      name: "offline",
      kind: "member",
      roleLabel: "worker",
      status: "inactive",
      sessionState: "stopped",
    },
  );
  payloads["/api/teams/demo/members"] = okJson(membersPayload);
  const harness = createHarness({
    fetchImpl: async (url) => payloads[url] ?? failedJson(404, "Not Found"),
  });

  await harness.start();
  const input = harness.document.getElementById("composerInput");
  input.value = "保留这段草稿";

  await memberButton(harness.document, "alice").dispatch("click");
  assert.deepEqual(Array.from(harness.context.state.composerMentions), ["alice"]);
  assert.equal(harness.context.state.selectedMemberName, "alice");
  assert.equal(input.value, "保留这段草稿");
  assert.equal(harness.document.activeElement, input);

  await memberButton(harness.document, "bob").dispatch("click", { ctrlKey: true });
  await memberButton(harness.document, "lead").dispatch("click", { metaKey: true });
  assert.deepEqual(Array.from(harness.context.state.composerMentions), ["alice", "bob", "lead"]);
  assert.match(memberCardMarkup(harness.document, "alice"), /recipient-selected/);
  assert.match(memberCardMarkup(harness.document, "alice"), /aria-pressed="true"/);
  assert.match(memberCardMarkup(harness.document, "alice"), /recipient-marker/);
  assert.match(memberCardMarkup(harness.document, "lead"), /\bactive\b/);

  await memberButton(harness.document, "bob").dispatch("click", { ctrlKey: true });
  await memberButton(harness.document, "alice").dispatch("click", { ctrlKey: true });
  assert.deepEqual(Array.from(harness.context.state.composerMentions), ["lead"]);

  await memberButton(harness.document, "lead").dispatch("click", { ctrlKey: true });
  assert.deepEqual(Array.from(harness.context.state.composerMentions), ["lead"]);

  await memberButton(harness.document, "offline").dispatch("click");
  assert.deepEqual(Array.from(harness.context.state.composerMentions), ["lead"]);
  assert.equal(harness.context.state.selectedMemberName, "offline");
  assert.match(harness.document.getElementById("composerStatus").textContent, /不可.*收件人/);
});

test("composer listbox selection updates member recipient markers without moving detail", async () => {
  const payloads = basePayloads();
  const membersPayload = await payloads["/api/teams/demo/members"].json();
  membersPayload.members.push({
    name: "bob",
    kind: "member",
    roleLabel: "worker",
    status: "active",
    sessionState: "running",
  });
  payloads["/api/teams/demo/members"] = okJson(membersPayload);
  const harness = createHarness({
    hash: "#member=lead",
    fetchImpl: async (url) => payloads[url] ?? failedJson(404, "Not Found"),
  });

  await harness.start();
  const select = harness.document.getElementById("composerMention");
  select.value = "alice";
  select.selectedOptions = [{ value: "alice" }, { value: "bob" }];
  await select.dispatch("change");

  assert.deepEqual(Array.from(harness.context.state.composerMentions), ["alice", "bob"]);
  assert.equal(harness.context.state.selectedMemberName, "lead");
  assert.match(memberCardMarkup(harness.document, "alice"), /recipient-selected/);
  assert.match(memberCardMarkup(harness.document, "bob"), /recipient-selected/);
  assert.doesNotMatch(memberCardMarkup(harness.document, "lead"), /recipient-selected/);

  select.selectedOptions = [];
  select.value = "";
  await select.dispatch("change");
  assert.deepEqual(Array.from(harness.context.state.composerMentions), ["alice", "bob"]);

  harness.context.state.members = harness.context.state.members.filter(
    (member) => member.name !== "alice" && member.name !== "bob",
  );
  harness.context.renderShell();
  assert.deepEqual(Array.from(harness.context.state.composerMentions), ["lead"]);
  assert.match(memberCardMarkup(harness.document, "lead"), /recipient-selected/);
});

test("multi-recipient member selection submits the exact mentions", async () => {
  const payloads = basePayloads();
  const membersPayload = await payloads["/api/teams/demo/members"].json();
  membersPayload.members.push({
    name: "bob",
    kind: "member",
    roleLabel: "worker",
    status: "active",
    sessionState: "running",
  });
  payloads["/api/teams/demo/members"] = okJson(membersPayload);
  let submitted = null;
  const harness = createHarness({
    fetchImpl: async (url, options = {}) => {
      if (url === "/api/teams/demo/rooms/main/messages" && options.method === "POST") {
        submitted = JSON.parse(options.body);
        return okJson({ id: "m-recipient-sync" });
      }
      return payloads[url] ?? failedJson(404, "Not Found");
    },
  });

  await harness.start();
  await memberButton(harness.document, "alice").dispatch("click");
  await memberButton(harness.document, "bob").dispatch("click", { ctrlKey: true });
  harness.document.getElementById("composerInput").value = "一起检查这个任务";
  await harness.context.submitComposer();

  assert.deepEqual(Array.from(submitted.mentions), ["alice", "bob"]);
  assert.equal(submitted.body, "@alice @bob 一起检查这个任务");
});
