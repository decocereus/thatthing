import { areas, looseIdeas } from "../domain/Areas.ts";
import { guessArea } from "../domain/Filing.ts";
import { onceVisible, prefersReducedMotion } from "./motion.ts";

export const demoThoughts = [
  "what if the credits run backwards",
  "new hook for the reel",
  "client wants the poster in red",
];

const pauses = {
  type: 520,
  letter: 52,
  save: 800,
  close: 680,
  hideToast: 2100,
  loop: 3900,
  reopen: 1600,
};

const element = <K extends keyof HTMLElementTagNameMap>(tag: K, className: string, text = "") => {
  const node = document.createElement(tag);
  node.className = className;
  node.textContent = text;
  return node;
};

export const initCapture = (root: HTMLElement): void => {
  const find = <T extends Element>(selector: string) => root.querySelector<T>(selector)!;
  const panel = find<HTMLElement>(".panel");
  const input = find<HTMLInputElement>("input");
  const ring = find<SVGGElement>(".ring");
  const ringDots = [...root.querySelectorAll(".rd")];
  const mirror = find<HTMLElement>(".mir");
  const mirrorText = find<HTMLElement>(".mirw");
  const footDot = find<HTMLElement>(".foot .dot");
  const label = find<HTMLElement>(".foot .roll");
  const toast = find<HTMLElement>(".toast");
  const pill = find<HTMLButtonElement>(".pill");

  const state = {
    isOpen: true,
    text: input.value,
    isTyping: false,
    savingTo: undefined as number | undefined,
    isDemo: true,
    demoIndex: 0,
    run: 0,
    keys: 0,
    saves: 0,
    counts: areas.map((area) => area.saves),
  };
  let shownLabel = label.textContent ?? "";
  let shownTail = "caret";

  const later = (ms: number, next: () => void) => {
    const run = state.run;
    setTimeout(() => {
      if (run === state.run) next();
    }, ms);
  };

  const render = () => {
    const saving = state.savingTo !== undefined;
    const area = state.savingTo ?? guessArea(state.text);
    const name = area === undefined ? undefined : areas[area]?.name;
    const color = area === undefined ? undefined : `var(--a${area})`;

    panel.classList.toggle("open", state.isOpen);
    panel.classList.toggle("empty", state.text === "");
    panel.classList.toggle("sav", saving);
    panel.inert = !state.isOpen;
    panel.style.setProperty("--ac", color ?? "var(--acc)");
    pill.classList.toggle("on", !state.isOpen);
    pill.tabIndex = state.isOpen ? -1 : 0;

    ring.style.transform = `rotate(${state.keys * 12 + state.saves * 60}deg)`;
    ringDots.forEach((dot, index) =>
      dot.classList.toggle("pl", !saving && state.keys > 0 && state.keys % 6 === index),
    );

    const mirrored = state.isDemo || saving;
    if (input.value !== state.text) input.value = state.text;
    input.classList.toggle("gh", mirrored);
    mirror.hidden = !mirrored || state.text === "";
    mirrorText.textContent = state.text;
    const tail = saving ? "fly" : "caret";
    if (tail !== shownTail) {
      shownTail = tail;
      const next = saving ? element("span", "flyx") : element("span", "caret");
      if (saving) next.append(element("i", "fly"));
      mirrorText.nextElementSibling?.replaceWith(next);
    }

    footDot.style.background = color ?? "var(--tx3)";
    const prefix =
      name === undefined ? "Engram will file it" : saving ? "Saved to " : "Filing under ";
    if (prefix + (name ?? "") !== shownLabel) {
      shownLabel = prefix + (name ?? "");
      const line = element("span", "", prefix);
      if (name !== undefined) line.append(element("b", "", name));
      label.replaceChildren(line);
    }
  };

  const showToast = (area: number) => {
    const count = state.counts[area] ?? 0;
    const dot = element("i", "dot");
    dot.style.background = `var(--a${area})`;
    const text = element("span", "", "Saved to ");
    text.append(element("b", "", areas[area]?.name));
    const number = element("span", "roll num");
    const was = element("span", "was", String(count - 1));
    was.setAttribute("aria-hidden", "true");
    number.append(was, element("span", "now", String(count)));
    toast.replaceChildren(dot, text, number);
    toast.classList.add("on");
    const saves = state.saves;
    setTimeout(() => {
      if (saves === state.saves) toast.classList.remove("on");
    }, pauses.hideToast);
  };

  const reopen = () => {
    state.isOpen = true;
    render();
    input.focus({ preventScroll: true });
  };

  const typeLetter = () => {
    if (!state.isTyping) return;
    const thought = demoThoughts[state.demoIndex] ?? "";
    state.text = thought.slice(0, state.text.length + 1);
    state.keys++;
    if (state.text.length < thought.length) {
      render();
      later(pauses.letter, typeLetter);
    } else {
      state.isTyping = false;
      render();
      later(pauses.save, save);
    }
  };

  const startTyping = () => {
    state.isTyping = true;
    render();
    later(pauses.letter, typeLetter);
  };

  const loop = () => {
    state.isOpen = true;
    state.demoIndex = (state.demoIndex + 1) % demoThoughts.length;
    render();
    later(pauses.type, startTyping);
  };

  const close = () => {
    const area = state.savingTo ?? looseIdeas;
    state.isOpen = false;
    state.text = "";
    state.savingTo = undefined;
    showToast(area);
    render();
    later(state.isDemo ? pauses.loop : pauses.reopen, state.isDemo ? loop : reopen);
  };

  function save() {
    if (!state.isOpen || state.savingTo !== undefined || state.text.trim() === "") return;
    const area = guessArea(state.text) ?? looseIdeas;
    state.isTyping = false;
    state.savingTo = area;
    state.saves++;
    state.counts[area] = (state.counts[area] ?? 0) + 1;
    render();
    setTimeout(close, pauses.close);
  }

  const takeOver = () => {
    if (!state.isDemo) return;
    state.isDemo = false;
    if (state.savingTo === undefined) {
      state.run++;
      if (state.isTyping) state.text = "";
      state.isTyping = false;
    }
    render();
  };

  input.addEventListener("focus", takeOver);
  input.addEventListener("input", () => {
    if (state.savingTo !== undefined) return;
    state.text = input.value;
    state.keys++;
    render();
  });
  input.addEventListener("keydown", (event) => {
    if (event.isComposing) return;
    if (event.key === "Enter") {
      event.preventDefault();
      save();
    } else if (event.key === "Escape") {
      event.preventDefault();
      state.isOpen = false;
      state.isDemo = false;
      state.run++;
      render();
    }
  });
  pill.addEventListener("click", () => {
    state.isDemo = false;
    state.isTyping = false;
    state.run++;
    reopen();
  });

  onceVisible(root, () => {
    if (!state.isDemo || prefersReducedMotion()) return;
    state.text = "";
    render();
    later(pauses.type, startTyping);
  });
};
