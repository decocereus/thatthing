import { initSaves } from "./capture";
export const initTour = (root: HTMLElement): void => {
  const tabs = [...root.querySelectorAll<HTMLButtonElement>("[role=tab]")];
  const panels = [...root.querySelectorAll<HTMLElement>("[role=tabpanel]")];
  const select = (index: number) => {
    tabs.forEach((tab, i) => {
      tab.tabIndex = i === index ? 0 : -1;
      tab.setAttribute("aria-selected", String(i === index));
      panels[i]!.hidden = i !== index;
    });
    tabs[index]!.focus({ preventScroll: true });
  };
  tabs.forEach((tab, index) => {
    tab.addEventListener("click", () => select(index));
    tab.addEventListener("keydown", (event) => {
      const targets: Record<string, number> = {
        ArrowLeft: (index + tabs.length - 1) % tabs.length,
        ArrowRight: (index + 1) % tabs.length,
        Home: 0,
        End: tabs.length - 1,
      };
      const next = targets[event.key];
      if (next === undefined) return;
      event.preventDefault();
      select(next);
    });
  });
  initSaves(root, select);
  const questions = [...root.querySelectorAll<HTMLButtonElement>("[data-question]")];
  const answers = root.querySelectorAll<HTMLElement>("[data-answer]");
  questions.forEach((button) =>
    button.addEventListener("click", () => {
      questions.forEach((q) => q.setAttribute("aria-pressed", String(button === q)));
      answers.forEach((answer, i) => (answer.hidden = String(i) !== button.dataset.question));
    }),
  );
};
