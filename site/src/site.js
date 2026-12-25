// Theme, copy buttons, documentation search. The site works without it.
const root = document.documentElement;
const wanted = localStorage.getItem("theme") ?? (matchMedia("(prefers-color-scheme: light)").matches ? "light" : "dark");
root.dataset.theme = wanted;
document.querySelector(".theme").addEventListener("click", () => {
  root.dataset.theme = root.dataset.theme === "light" ? "dark" : "light";
  localStorage.setItem("theme", root.dataset.theme);
});

for (const b of document.querySelectorAll(".copy"))
  b.addEventListener("click", async () => {
    await navigator.clipboard.writeText(b.parentElement.querySelector("code").textContent);
    b.textContent = "Copied";
    setTimeout(() => (b.textContent = "Copy"), 1500);
  });

const side = document.querySelector(".side");
if (side && matchMedia("(max-width: 820px)").matches) side.open = false;
side?.querySelector("nav a[aria-current]")?.scrollIntoView({ block: "nearest" });

const input = document.querySelector(".search input");
if (input) {
  const hits = document.querySelector(".hits");
  let pages;
  const find = (q) => {
    const words = q.toLowerCase().split(/\s+/).filter(Boolean);
    const found = [];
    for (const p of pages) {
      const has = (s) => words.every((w) => s.toLowerCase().includes(w));
      if (has(p.t)) found.push([3, p.t, "", p.u]);
      for (const [text, id] of p.h) if (has(text)) found.push([2, text, p.t, `${p.u}#${id}`]);
      if (has(p.b) && !has(p.t)) found.push([1, p.t, "in the text", p.u]);
    }
    return found.sort((a, b) => b[0] - a[0]).slice(0, 8);
  };
  input.addEventListener("input", async () => {
    pages ??= await (await fetch("search.json")).json();
    const q = input.value.trim();
    hits.hidden = q.length < 2;
    if (hits.hidden) return;
    hits.replaceChildren(
      ...find(q).map(([, title, where, url]) => {
        const a = document.createElement("a");
        a.href = url;
        a.textContent = title;
        if (where) a.append(Object.assign(document.createElement("small"), { textContent: where }));
        return a;
      }),
    );
    if (!hits.children.length) hits.append(Object.assign(document.createElement("p"), { textContent: "Nothing found." }));
  });
  document.addEventListener("keydown", (e) => {
    if (e.key === "/" && document.activeElement === document.body) {
      e.preventDefault();
      input.focus();
    }
  });
}
