// The menu-bar popover: every row is one verb, and Esc closes it.

const { invoke } = window.__TAURI__.core;

for (const row of document.querySelectorAll("[data-item]")) {
  row.addEventListener("click", (event) => {
    event.preventDefault();
    invoke("menu", { item: row.dataset.item }).catch(() => {});
  });
}

window.addEventListener("keydown", (event) => {
  if (event.key === "Escape") invoke("menu", { item: "close" }).catch(() => {});
});

invoke("ready")
  .then((info) => {
    document.getElementById("chord").textContent = info.hotkey || "";
  })
  .catch(() => {});
