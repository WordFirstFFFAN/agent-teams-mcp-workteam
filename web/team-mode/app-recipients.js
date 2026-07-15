// Recipient selection state shared by the left member list and message composer.
// Detail navigation stays single-select (`selectedMemberName`), while recipients
// may be multi-select (`composerMentions`).

function composerRecipientCandidates() {
  const all = state.members || [];
  const lead = all.find((member) => member.kind === "lead");
  const workers = all
    .filter((member) => member.kind !== "lead")
    .filter((member) => member.name !== "user")
    .filter((member) => (member.status || "active") === "active")
    .sort((a, b) => a.name.localeCompare(b.name));
  return lead ? [lead, ...workers] : workers;
}

function normalizedComposerMentions(mentions = state.composerMentions, { fallback = true } = {}) {
  const candidates = composerRecipientCandidates();
  const candidateNames = new Set(candidates.map((member) => member.name));
  const chosen = [];
  const seen = new Set();
  for (const name of mentions || []) {
    if (!candidateNames.has(name) || seen.has(name)) continue;
    seen.add(name);
    chosen.push(name);
  }
  if (!chosen.length && fallback && candidates[0]) {
    chosen.push(candidates[0].name);
  }
  return chosen;
}

function reconcileComposerMentions(options = {}) {
  state.composerMentions = normalizedComposerMentions(state.composerMentions, options);
  return state.composerMentions;
}

function updateComposerRecipientsForMember(name, { additive = false } = {}) {
  const candidateNames = new Set(composerRecipientCandidates().map((member) => member.name));
  const current = reconcileComposerMentions();
  if (!candidateNames.has(name)) {
    return { changed: false, mentions: current };
  }

  if (!additive) {
    state.composerMentions = [name];
  } else if (current.includes(name)) {
    state.composerMentions = current.length > 1 ? current.filter((item) => item !== name) : current;
  } else {
    state.composerMentions = [...current, name];
  }
  return { changed: true, mentions: state.composerMentions };
}

function updateComposerRecipientsFromSelect(select) {
  const previous = reconcileComposerMentions();
  const requested = Array.from(select?.selectedOptions || [])
    .map((option) => option.value)
    .filter(Boolean);
  const next = normalizedComposerMentions(requested, { fallback: false });
  state.composerMentions = next.length ? next : previous;
  renderLeftPane();
  renderComposer();
}

function memberRecipientLabel(member, sendable) {
  const key = sendable ? "composerRecipientCardHint" : "composerMemberUnavailableHint";
  return t(key).replace("{name}", member.name);
}

function activateMemberFromList(name, { additive = false } = {}) {
  const member = (state.members || []).find((item) => item.name === name);
  if (!member) return { changed: false, mentions: reconcileComposerMentions() };

  state.selectedMemberName = name;
  state.selectedMessageId = null;
  state.detailTab = "session";
  clearMemberDetailCache();
  state.detailError = "";
  const result = updateComposerRecipientsForMember(name, { additive });
  setDeepLink("member", name);
  renderShell();

  if (result.changed) {
    const input = document.getElementById("composerInput");
    if (input && typeof input.focus === "function") {
      input.focus({ preventScroll: true });
    }
  } else {
    setComposerStatus("error", t("composerRecipientUnavailable"));
  }
  return result;
}

Object.assign(globalThis, {
  composerRecipientCandidates,
  normalizedComposerMentions,
  reconcileComposerMentions,
  updateComposerRecipientsForMember,
  updateComposerRecipientsFromSelect,
  memberRecipientLabel,
  activateMemberFromList,
});
