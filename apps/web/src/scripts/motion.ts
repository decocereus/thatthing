/** Whether the system asks for less motion. Demos don't play by themselves then. */
export const prefersReducedMotion = (): boolean =>
  matchMedia("(prefers-reduced-motion: reduce)").matches;

/** Calls `seen` once, when 15% of `element` first scrolls into view. */
export const onceVisible = (element: Element, seen: () => void): void => {
  if (!("IntersectionObserver" in window)) return;
  const observer = new IntersectionObserver(
    (entries) => {
      if (!entries.some((entry) => entry.isIntersecting)) return;
      observer.disconnect();
      seen();
    },
    { threshold: 0.15 },
  );
  observer.observe(element);
};
