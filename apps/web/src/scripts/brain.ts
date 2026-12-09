import { onceVisible, prefersReducedMotion } from "./motion.ts";

const pause = 1500;

export const initBrainGrowth = (root: HTMLElement): void => {
  const cloud = root.querySelector<HTMLElement>(".b-cloud")!;
  const captions = [...root.querySelectorAll<HTMLButtonElement>(".b-caps button")];
  const last = captions.length - 1;
  let stage = last;
  let growing = false;
  let played = false;

  const show = (next: number) => {
    stage = next;
    cloud.className = `b-cloud s${next}`;
    captions.forEach((caption, index) => {
      caption.classList.toggle("on", index === next);
      caption.setAttribute("aria-pressed", String(index === next));
    });
  };

  const grow = () => {
    if (!growing) return;
    show(stage + 1);
    if (stage < last) setTimeout(grow, pause);
    else growing = false;
  };

  onceVisible(cloud, () => {
    if (played || prefersReducedMotion()) return;
    played = true;
    growing = true;
    show(0);
    setTimeout(grow, pause);
  });

  captions.forEach((caption, index) =>
    caption.addEventListener("click", () => {
      growing = false;
      played = true;
      show(index);
    }),
  );
};
