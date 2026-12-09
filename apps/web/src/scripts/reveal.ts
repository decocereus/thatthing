/**
 * Fades the page's `.rv` elements in as each scrolls into view, by adding
 * `.in`. The inline script in the page's head puts `.anim` on <html> first,
 * which is what hides them.
 */
export const initReveal = (): void => {
  if (!document.documentElement.classList.contains("anim")) return;
  const observer = new IntersectionObserver(
    (entries) => {
      for (const entry of entries) {
        if (!entry.isIntersecting) continue;
        entry.target.classList.add("in");
        observer.unobserve(entry.target);
      }
    },
    { threshold: 0.15 },
  );
  document.querySelectorAll(".rv").forEach((element) => observer.observe(element));
};
