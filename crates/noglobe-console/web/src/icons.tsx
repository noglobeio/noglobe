// Icon system: every icon, illustration and logo is an SVG file under
// assets/, compiled to React by scripts/gen-icons.mjs (allowlist-validated).
import { Brand } from "./icons.generated";

export { Icon, Illustration, type IconName } from "./icons.generated";

/** Full brand mark (≥ 40 px): six isometric cubes held by three orbits. */
export const LogoMark = Brand.LogoMark;
/** Simplified mark for small sizes (≤ 32 px). */
export const LogoMarkSmall = Brand.LogoMarkSmall;
