/** Render an entire cropped frame without distorting its aspect ratio. */
export function containedFrameRect(
  containerWidth: number,
  containerHeight: number,
  frameWidth: number,
  frameHeight: number,
) {
  if (containerWidth <= 0 || containerHeight <= 0 || frameWidth <= 0 || frameHeight <= 0) {
    return { left: 0, top: 0, width: containerWidth, height: containerHeight };
  }
  const scale = Math.min(containerWidth / frameWidth, containerHeight / frameHeight);
  const width = frameWidth * scale;
  const height = frameHeight * scale;
  return {
    left: (containerWidth - width) / 2,
    top: (containerHeight - height) / 2,
    width,
    height,
  };
}
