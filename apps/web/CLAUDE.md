# Engram website

The marketing page, built as a static Astro site with about 3 KB of JavaScript.

## Commands

- `pnpm dev` starts the dev server.
- `pnpm build` type-checks with `astro check`, then writes static HTML to `dist/`.
- `pnpm preview` serves the build in the background. `pnpm exec astro preview stop` stops it.

TypeScript is pinned to 6 because `astro check` does not support TypeScript 7 yet.

## Layout

- `src/pages/index.astro` is the page, in page order.
- `src/components/` holds the Astro components. `HeroShot`, `CaptureDemo` and `BrainGrowth` each end with a `<script>` that starts their behaviour.
- `src/scripts/` holds that behaviour as plain TypeScript working on the DOM.
- `src/domain/` holds the sample data and pure logic: areas, the brain's dots, the filing guess, the saves in the app window.
- `src/styles/` is plain CSS. `tokens.css` is the Mac app's Graphite Quiet tokens, `app-window.css` draws the app window, `site.css` is the page, `capture.css` is the capture demo.

## Rules

- No cards. Structure comes from the two guide lines, hairlines, lists and type.
- Sentences with chips in them stay on one line in the markup. A line break there puts a space before the punctuation.
- The design source is `docs/design/explorations/engram-website.html`.
