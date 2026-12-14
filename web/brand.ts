import mark from "./runtap.svg?raw";

export function brandIcon(size: string) {
  const svg = new DOMParser().parseFromString(mark, "image/svg+xml").documentElement;
  svg.setAttribute("width", size);
  svg.setAttribute("height", size);
  svg.setAttribute("aria-hidden", "true");
  return svg;
}
