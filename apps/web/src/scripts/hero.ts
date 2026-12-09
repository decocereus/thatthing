import { prefersReducedMotion } from "./motion.ts";

export const initHero = (root: HTMLElement): void => {
  const tabs = [...root.querySelectorAll<HTMLButtonElement>("[role=tab]")];
  const screens = [...root.querySelectorAll<HTMLElement>(".scr")];
  let current = 0;

  const show = (index: number) => {
    current = index;
    tabs.forEach((tab, i) => {
      tab.classList.toggle("on", i === index);
      tab.setAttribute("aria-selected", String(i === index));
    });
    screens.forEach((screen, i) => screen.classList.toggle("on", i === index));
  };

  const timer = prefersReducedMotion()
    ? undefined
    : setInterval(() => show((current + 1) % tabs.length), 5000);
  tabs.forEach((tab, index) =>
    tab.addEventListener("click", () => {
      clearInterval(timer);
      show(index);
    }),
  );
};
