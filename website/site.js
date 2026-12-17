"use strict";

const $ = selector => document.querySelector(selector);
const all = selector => [...document.querySelectorAll(selector)];
const video = $("video");
const notice = $("#notice");
let noticeTimer;

function announce(message) {
  clearTimeout(noticeTimer);
  notice.textContent = message;
  noticeTimer = setTimeout(() => { notice.textContent = ""; }, 3200);
}

// A single player keeps repeated clicks from layering sounds over each other.
let player;
function stopChime() {
  player?.pause();
  player = null;
  for (const button of all(".listen.playing")) {
    button.classList.remove("playing");
    button.setAttribute("aria-label", button.dataset.label);
    button.querySelector("use").setAttribute("href", "#i-play");
  }
}

function playChime(name) {
  stopChime();
  video.pause();
  const audio = new Audio("media/" + name + ".wav");
  player = audio;
  for (const button of all(".listen").filter(b => b.dataset.chime === name)) {
    button.classList.add("playing");
    button.dataset.label = button.getAttribute("aria-label");
    button.setAttribute("aria-label", button.dataset.label.replace("Play ", "Stop "));
    button.querySelector("use").setAttribute("href", "#i-stop");
  }
  audio.onended = () => { if (player === audio) stopChime(); };
  audio.play().catch(() => {
    if (player === audio) {
      stopChime();
      announce("Couldn’t play the chime. Check your browser’s audio settings.");
    }
  });
}

for (const button of all(".listen")) {
  button.onclick = () => button.classList.contains("playing") ? stopChime() : playChime(button.dataset.chime);
}
video.addEventListener("play", stopChime);
$(".watch").onclick = event => {
  if (event.ctrlKey || event.metaKey || event.shiftKey || event.altKey) return;
  stopChime();
  video.play().catch(() => announce("Use the film controls or download the MP4."));
};

// Keep pristine copies before visitors dismiss or act on the opening examples.
const examples = new Map(all(".showcase .toast").map(t => [t.dataset.example, t.cloneNode(true)]));
const restore = $(".restore");
restore.onclick = () => {
  for (const toast of all(".showcase .toast")) toast.hidden = false;
  restore.hidden = true;
  $(".showcase .dismiss").focus({preventScroll: true});
};
for (const slot of all("[data-sample]")) {
  const toast = examples.get(slot.dataset.sample).cloneNode(true);
  toast.querySelector(".dismiss").remove();
  toast.querySelector(".replies")?.remove();
  slot.append(toast);
}

const stack = $(".stack");
const statusLine = $("#status");
const example = $("#example");
const progress = $("#progress");
const audible = $("#audible");
const send = $("#send");
const levels = all("[name=urgency]");
const initialLevel = {export: "low", message: "normal", alert: "critical"};
const chimes = {low: "droplet", normal: "halo", critical: "meteor"};
const selectedLevel = () => $("[name=urgency]:checked").value;
const timers = new Map();
let draft = null;

function retire(toast) {
  clearTimeout(timers.get(toast));
  timers.delete(toast);
  if (toast === draft) draft = null;
  toast.remove();
}

function dismiss(event) {
  const toast = event.target.closest(".toast");
  if (!toast || toast.closest(".tracks")) return;
  const action = event.target.closest(".replies button");
  if (event.type === "click" && !action && !event.target.closest(".dismiss")) return;
  event.preventDefault();
  const feedback = action ? "Demo reply · " + action.textContent : "Dismissed " + toast.querySelector("strong").textContent;
  const focused = toast.contains(document.activeElement);
  if (stack.contains(toast)) {
    retire(toast);
    if (focused) (stack.querySelector(".dismiss") || send).focus({preventScroll: true});
    statusLine.textContent = feedback;
  } else {
    toast.hidden = true;
    restore.hidden = false;
    if (focused) restore.focus({preventScroll: true});
    announce(feedback);
  }
}
document.addEventListener("click", dismiss);
document.addEventListener("contextmenu", dismiss);

function expireAfterFiveSeconds(toast) {
  let left = 5000;
  let start;
  function update() {
    const paused = toast.matches(":focus-within") || (matchMedia("(hover: hover)").matches && toast.matches(":hover"));
    if (paused && timers.has(toast)) {
      clearTimeout(timers.get(toast));
      timers.delete(toast);
      left -= performance.now() - start;
    } else if (!paused && !timers.has(toast) && toast.isConnected) {
      start = performance.now();
      timers.set(toast, setTimeout(() => {
        retire(toast);
        statusLine.textContent = "Alert expired. Send another to try a different setting.";
      }, left));
    }
  }
  for (const event of ["pointerenter", "pointerleave", "focusin", "focusout"]) {
    toast.addEventListener(event, () => queueMicrotask(update));
  }
  update();
}

function place(toast) {
  if (stack.childElementCount === 5) retire(stack.lastElementChild);
  stack.prepend(toast);
  stack.scrollTop = 0;
}

function setProgress(toast, value) {
  toast.querySelector("progress").value = value;
  toast.querySelector(".meter span").textContent = value + "%";
}

function preview() {
  if (draft) retire(draft);
  const level = selectedLevel();
  $(".slider").hidden = example.value !== "export";
  $("output").textContent = progress.value + "%";
  for (const b of all(".controls .listen")) b.hidden = b.dataset.chime !== chimes[level];
  draft = examples.get(example.value).cloneNode(true);
  draft.className = "toast " + level;
  const head = draft.querySelector(".toast-head");
  head.querySelector("span")?.remove();
  if (level === "critical") head.append(" · Critical");
  if (example.value === "export") setProgress(draft, progress.value);
  place(draft);
  statusLine.textContent = "Preview · Send to start. Right-click or use × to dismiss.";
}

function updateDesktop() {
  stack.dataset.position = $("#corner").value;
  stack.classList.toggle("default", $("#theme").value === "Default");
  stack.scrollTop = 0;
}
function chooseExample() {
  for (const input of levels) input.checked = input.value === initialLevel[example.value];
  preview();
}
example.onchange = chooseExample;
for (const radio of levels) radio.onchange = preview;
$("#corner").onchange = $("#theme").onchange = updateDesktop;
progress.oninput = () => {
  if (!draft) preview();
  setProgress(draft, progress.value);
  $("output").textContent = progress.value + "%";
};

send.onclick = () => {
  if (!draft) preview();
  const toast = draft;
  draft = null;
  const level = selectedLevel();
  if (audible.checked) playChime(chimes[level]);
  if (level !== "critical") expireAfterFiveSeconds(toast);
  statusLine.textContent = toast.querySelector("strong").textContent + " · " + level +
    (level === "critical" ? " · stays until dismissed" : " · 5 seconds");
  if (example.value === "export" && !matchMedia("(prefers-reduced-motion: reduce)").matches) {
    const target = Number(progress.value);
    const start = performance.now();
    function frame(now) {
      if (!toast.isConnected) return;
      const fraction = Math.min(1, Math.max(0, now - start) / 550);
      setProgress(toast, Math.round(fraction * target));
      if (fraction < 1) requestAnimationFrame(frame);
    }
    requestAnimationFrame(frame);
  }
};

$("#reset").onclick = () => {
  for (const toast of [...stack.children]) retire(toast);
  stopChime();
  for (const input of all(".controls select")) input.selectedIndex = 0;
  progress.value = progress.defaultValue;
  audible.checked = false;
  updateDesktop();
  chooseExample();
};
updateDesktop();
chooseExample();

// All install paths and hashes are usable with JavaScript disabled.
const releases = all(".release");
const channel = $("#channel");
function choosePackages() {
  const system = $("[name=system]:checked").value;
  for (const release of releases) release.hidden = channel.value !== release.dataset.version;
  for (const pair of all(".packages")) pair.hidden = system !== pair.dataset.system;
}
for (const {dataset} of releases) {
  channel.add(new Option(dataset.kind + " · " + dataset.version, dataset.version));
}
channel.onchange = choosePackages;
for (const radio of all("[name=system]")) radio.onchange = choosePackages;
choosePackages();
$("#channel-label").hidden = releases.length === 1;
$("#choices").hidden = false;

for (const button of all(".copy")) {
  button.hidden = false;
  button.onclick = async () => {
    const code = button.nextElementSibling;
    try {
      await navigator.clipboard.writeText(code.textContent);
      announce("Copied verification and install commands.");
    } catch {
      code.focus();
      const range = document.createRange();
      range.selectNodeContents(code);
      const selection = window.getSelection();
      selection.removeAllRanges();
      selection.addRange(range);
      announce("Commands selected. Use your browser’s Copy command.");
    }
  };
}

document.documentElement.classList.add("ready");
