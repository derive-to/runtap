export { clsx as cn } from "clsx";

export type WithElementRef<T, U extends HTMLElement = HTMLElement> = T & { ref?: U | null };
export type WithoutChildren<T> = Omit<T, "children">;
