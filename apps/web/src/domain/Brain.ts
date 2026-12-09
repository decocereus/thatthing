// The brain picture: a cloud of dots, one per save, inside a brain outline.
// Every drawing of it comes from the same seeded points, so the hero window
// and the growth section show the same brain.

interface Anchor {
  readonly x: number;
  readonly y: number;
  // Where the area's name is drawn.
  readonly labelX: number;
  readonly labelY: number;
}

/** The middle of each area, in the order of `areas`. */
export const anchors: ReadonlyArray<Anchor> = [
  { x: 440, y: 168, labelX: 452, labelY: 140 },
  { x: 320, y: 104, labelX: 320, labelY: 94 },
  { x: 336, y: 228, labelX: 336, labelY: 220 },
  { x: 188, y: 160, labelX: 188, labelY: 152 },
  { x: 182, y: 290, labelX: 182, labelY: 282 },
];

/** The area whose dots are lit, and whose name is. */
export const litArea = 0;

export const viewBox = "60 30 520 344";

interface Dot {
  readonly x: number;
  readonly y: number;
  readonly radius: number;
  readonly opacity: number;
  readonly area: number;
}

// Lehmer generator: the same seed gives the same cloud on every build.
const random = (seed: number) => {
  let state = seed;
  return () => {
    state = (state * 16807) % 2147483647;
    return state / 2147483647;
  };
};

// Two lobes and a stem.
const inBrain = (x: number, y: number): boolean => {
  const a = (x - 316) / 206;
  const b = (y - 172) / 118;
  const c = (x - 186) / 78;
  const d = (y - 288) / 38;
  return (
    (a * a + b * b < 1 && y < 264) ||
    c * c + d * d < 1 ||
    (Math.abs(x - 268 + (y - 288) * 0.12) < 12 && y > 282 && y < 356)
  );
};

const nearestArea = (x: number, y: number): number => {
  let best = 0;
  let bestDistance = Infinity;
  anchors.forEach((anchor, index) => {
    const distance = (anchor.x - x) ** 2 + (anchor.y - y) ** 2;
    if (distance < bestDistance) {
      bestDistance = distance;
      best = index;
    }
  });
  return best;
};

const makeDots = (count: number): ReadonlyArray<Dot> => {
  const next = random(9091);
  const dots: Array<Dot> = [];
  for (let tries = 0; dots.length < count && tries < 40000; tries++) {
    const x = 90 + next() * 460;
    const y = 46 + next() * 320;
    if (!inBrain(x, y)) continue;
    const size = next();
    const area = nearestArea(x, y);
    const lit = area === litArea;
    dots.push({
      x: Math.round(x * 10) / 10,
      y: Math.round(y * 10) / 10,
      radius: size < 0.05 ? 3.1 : size < 0.22 ? 2 : 1.25,
      opacity: Math.round(((lit ? 0.6 : 0.2) + next() * (lit ? 0.4 : 0.26)) * 100) / 100,
      area,
    });
  }
  return dots;
};

/**
 * The whole cloud. A shorter prefix of it is the same brain with fewer
 * saves, which is how the growth section shows it filling in.
 */
export const dots: ReadonlyArray<Dot> = makeDots(860);

const curve = (from: Anchor, to: Anchor, dx: number, dy: number): string =>
  `M${from.x},${from.y} Q${(from.x + to.x) / 2 + dx},${(from.y + to.y) / 2 + dy} ${to.x},${to.y}`;

const pairs: ReadonlyArray<readonly [number, number]> = [
  [0, 1],
  [1, 3],
  [3, 4],
  [2, 3],
  [1, 2],
];

/** The faint links between areas. */
export const links: ReadonlyArray<string> = pairs.map(([from, to]) =>
  curve(anchors[from]!, anchors[to]!, 14, -26),
);

/** The one link an agent is following, from `activeFrom` to `activeTo`. */
export const activeFrom = anchors[2]!;
export const activeTo = anchors[litArea]!;
export const activeLink = curve(activeFrom, activeTo, 20, 34);
