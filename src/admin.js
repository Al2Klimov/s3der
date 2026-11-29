"use strict";
const $ = (id) => document.getElementById(id);
const el = (tag, props, ...kids) => {
  const e = Object.assign(document.createElement(tag), props || {});
  e.append(...kids);
  return e;
};
const q = (o) => new URLSearchParams(o).toString();
let current = null;

const pad = (n) => String(n).padStart(2, "0");
const toLocalInput = (secs) => {
  const d = new Date(secs * 1000);
  return `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())}T${pad(d.getHours())}:${pad(d.getMinutes())}:${pad(d.getSeconds())}`;
};

async function loadBuckets() {
  const buckets = await (await fetch("/api/buckets")).json();
  $("buckets").replaceChildren(...buckets.map((b) =>
    el("a", { className: "bucket", onclick: () => openBucket(b) }, b)));
}

async function openBucket(bucket) {
  current = bucket;
  $("title").textContent = bucket;
  const files = await (await fetch("/api/files?" + q({ bucket }))).json();
  const head = el("tr", {}, ...["Preview", "File", "Type", "Size", "Modified", "Expires"].map((h) => el("th", {}, h)));
  $("files").replaceChildren(head, ...files.map((f) => row(bucket, f)));
}

function row(bucket, f) {
  const url = "/file?" + q({ bucket, path: f.path });
  const picker = el("input", { type: "datetime-local", step: 1 });
  picker.value = toLocalInput(f.expires_at ?? Math.floor(Date.now() / 1000));
  const status = el("span", {}, f.expires_at ? "" : "never");
  const send = async (at) => {
    const r = await fetch("/api/expiry?" + q({ bucket, path: f.path }), {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ at }),
    });
    if (r.ok) {
      const j = await r.json();
      status.textContent = j.expires_at ? "" : "never";
      if (j.expires_at) picker.value = toLocalInput(j.expires_at);
    } else {
      status.textContent = "error " + r.status;
    }
  };
  const preview = f.content_type.startsWith("image/")
    ? el("img", { className: "preview", src: url, loading: "lazy" })
    : "";
  return el("tr", {},
    el("td", {}, preview),
    el("td", {}, el("a", { href: url, target: "_blank" }, f.path)),
    el("td", {}, f.content_type),
    el("td", {}, String(f.size)),
    el("td", {}, new Date(f.modified * 1000).toLocaleString()),
    el("td", {}, picker,
      el("button", { onclick: () => send(Math.floor(new Date(picker.value).getTime() / 1000)) }, "Set"),
      el("button", { onclick: () => send(null) }, "Disable"),
      status));
}

loadBuckets();
