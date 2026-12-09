import { prefersReducedMotion } from "./motion.ts";

/**
 * The tabs over the hero window. The window moves to the next screen every
 * five seconds until a tab is pressed, and not at all with reduced motion.
 */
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
