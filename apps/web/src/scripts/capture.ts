import { examples, kinds, searchable, type Category, type Save } from "../domain/Saves";
import { guessArea } from "../domain/Filing";
import { areas, looseIdeas } from "../domain/Areas";
import { paths } from "../components/icons";

function makeEntry(save: Save) {
  const article = document.createElement("article");
  const label = document.createElement("div");
  label.className = "metadata";
  const type = save.kind === "Notes" ? "note" : save.kind === "Links" ? "link" : "image";
  const svg = document.createElementNS("http://www.w3.org/2000/svg", "svg");
  svg.setAttribute("viewBox", "0 0 16 16");
  svg.setAttribute("class", "ic");
  svg.setAttribute("aria-hidden", "true");
  const icon = document.createElementNS(svg.namespaceURI, "path");
  icon.setAttribute("d", paths[type]);
  svg.append(icon);
  label.append(svg, save.kind.slice(0, -1) + " · " + save.date);
  const title = document.createElement("h4");
  title.textContent = save.title;
  const content = document.createElement("p");
  content.textContent = save.text;
  article.append(label, title, content);
  if (save.points) {
    const list = document.createElement("ul");
    for (const item of save.points) {
      const point = document.createElement("li");
      point.textContent = item;
      list.append(point);
    }
    article.append(list);
  }
  if (save.photo) {
    const img = document.createElement("img");
    img.src = "/cascades.webp";
    img.alt = "Mountain trails through the North Cascades";
    img.loading = "lazy";
    img.width = 1350;
    img.height = 540;
    article.append(img);
  }
  if (save.why) {
    const reason = document.createElement("p");
    reason.className = "why";
    reason.textContent = "Saved for · " + save.why;
    article.append(reason);
  }
  return article;
}

export function initSaves(root: HTMLElement, select: (index: number) => void) {
  const saves = [...examples];
  const form = root.querySelector<HTMLFormElement>("[data-compose]")!;
  const title = form.querySelector("input")!;
  const text = form.querySelector("textarea")!;
  const capture = root.querySelector<HTMLElement>(".capture [data-entries]")!;
  const results = root.querySelector<HTMLElement>(".recall-search + [data-entries]")!;
  const search = root.querySelector<HTMLInputElement>(".recall-search input")!;
  const heading = root.querySelector<HTMLElement>("[data-title]")!;
  const filters = [...root.querySelectorAll<HTMLButtonElement>("[data-kind]")];

  const render = (target: HTMLElement, items: Save[]) => {
    target.replaceChildren(...items.map(makeEntry));
    if (!items.length) {
      const empty = document.createElement("p");
      empty.textContent = "No matches. Try “hike” or “film”.";
      empty.className = "empty";
      target.append(empty);
    }
    target.scrollTop = 0;
  };
  const recall = () => {
    const words = search.value.trim().toLowerCase().split(/\s+/);
    render(
      results,
      saves.filter((save) => words.every((word) => searchable(save).includes(word))),
    );
  };
  const filter = (kind: Category) => {
    form.hidden = true;
    capture.hidden = false;
    heading.textContent = kind;
    filters.forEach((button) =>
      button.setAttribute("aria-pressed", String(button.dataset.kind === kind)),
    );
    render(
      capture,
      saves.filter((save) => kind === "All Items" || save.kind === kind),
    );
  };
  filters.forEach((button, i) => button.addEventListener("click", () => filter(kinds[i]!)));
  const find = (query: string) => {
    select(1);
    search.value = query;
    recall();
    search.focus({ preventScroll: true });
  };
  root.querySelector("[data-recall]")!.addEventListener("click", () => find(""));
  root
    .querySelectorAll<HTMLButtonElement>("[data-source]")
    .forEach((button) => button.addEventListener("click", () => find(button.dataset.source!)));
  search.addEventListener("input", recall);
  root.querySelectorAll("[data-new]").forEach((button) =>
    button.addEventListener("click", () => {
      capture.hidden = true;
      form.hidden = false;
      heading.textContent = "New note";
      title.focus({ preventScroll: true });
    }),
  );
  form.querySelector("[data-cancel]")!.addEventListener("click", () => {
    form.reset();
    filter("All Items");
    filters[0]!.focus({ preventScroll: true });
  });
  form.addEventListener("submit", (event) => {
    event.preventDefault();
    const name = title.value.trim();
    if (!name) return;
    const area = areas[guessArea(name + " " + text.value) ?? looseIdeas]!;
    saves.unshift({
      title: name,
      text: text.value.trim(),
      kind: "Notes",
      date: "Just now · " + area.name,
    });
    form.reset();
    filter("All Items");
    recall();
    capture.focus({ preventScroll: true });
  });
  filter("All Items");
  recall();
}
