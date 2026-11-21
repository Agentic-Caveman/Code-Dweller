/**
 * OpenUI's default theme embeds both its font family and fixed pixel sizes in
 * compound `font:` shorthand tokens. Updating only `fontBody` or
 * `fontSizeMd` does not change text rendered using those shorthands.
 *
 * Supply the entire typography family to ThemeProvider, including portals.
 * This retains the vendor's weight/line-height hierarchy and the selected
 * 12–14px small, 16px body, 16–32px heading scale while using the same Geist
 * faces and --ui-scale density setting as the rest of Code Dweller.
 */
const body = '"Geist", sans-serif';
const code = '"Geist Mono", monospace';
const scaled = (size: number) => `calc(${size}px * var(--ui-scale, 1))`;
const font = (weight: number, size: number, lineHeight: number, family = body) =>
  `${weight} ${scaled(size)}/${lineHeight} ${family}`;

export const cavemanOpenUITypography = {
  fontBody: body,
  fontHeading: body,
  fontLabel: body,
  fontNumbers: body,
  fontCode: code,
  fontSize2xs: scaled(12),
  fontSizeXs: scaled(12),
  fontSizeSm: scaled(14),
  fontSizeMd: scaled(16),
  fontSizeLg: scaled(18),
  fontSizeXl: scaled(20),
  fontSize2xl: scaled(24),
  fontSize3xl: scaled(28),
  fontSize4xl: scaled(32),
  fontSize5xl: scaled(36),

  textBodyXs: font(400, 12, 1.5),
  textBodyXsHeavy: font(560, 12, 1.5),
  textBodySm: font(400, 14, 1.5),
  textBodySmHeavy: font(560, 14, 1.5),
  textBodyDefault: font(400, 16, 1.5),
  textBodyDefaultHeavy: font(560, 16, 1.5),
  textBodyLg: font(400, 18, 1.5),
  textBodyLgHeavy: font(560, 18, 1.5),

  textHeadingXs: font(600, 16, 1.25),
  textHeadingSm: font(600, 18, 1.25),
  textHeadingMd: font(600, 24, 1.1),
  textHeadingLg: font(600, 28, 1.1),
  textHeadingXl: font(700, 32, 1.1),

  textLabelXs: font(400, 12, 1.25),
  textLabelXsHeavy: font(560, 12, 1.25),
  textLabelSm: font(400, 14, 1.25),
  textLabelSmHeavy: font(560, 14, 1.25),
  textLabelDefault: font(400, 16, 1.25),
  textLabelDefaultHeavy: font(560, 16, 1.25),
  textLabelLg: font(400, 18, 1.25),
  textLabelLgHeavy: font(560, 18, 1.25),

  textNumbersXs: font(400, 12, 1.5),
  textNumbersXsHeavy: font(560, 12, 1.5),
  textNumbersSm: font(400, 14, 1.5),
  textNumbersSmHeavy: font(560, 14, 1.5),
  textNumbersDefault: font(400, 16, 1.5),
  textNumbersDefaultHeavy: font(560, 16, 1.5),
  textNumbersLg: font(400, 18, 1.5),
  textNumbersLgHeavy: font(560, 18, 1.5),
  textNumbersHeadingSm: font(600, 18, 1.25),
  textNumbersHeadingMd: font(600, 24, 1.1),
  textNumbersHeadingLg: font(600, 28, 1.1),
  textNumbersHeadingXl: font(600, 32, 1.1),

  textCodeSm: font(400, 12, 1.5, code),
  textCodeSmHeavy: font(700, 12, 1.5, code),
  textCodeDefault: font(400, 14, 1.5, code),
  textCodeDefaultHeavy: font(700, 14, 1.5, code),
};
