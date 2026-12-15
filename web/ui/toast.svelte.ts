export type ToastTone = "info" | "success" | "error";

export type ToastItem = {
  id: number;
  text: string;
  tone: ToastTone;
  duration: number;
};

let seq = 0;
const MAX_TOASTS = 4;

export const toastState = $state({
  items: [] as ToastItem[],
});

export function pushToast(text: string, tone: ToastTone = "info", duration = tone === "error" ? 6000 : 4200): number | undefined {
  const trimmed = text.trim();
  if (!trimmed) return;
  const existing = toastState.items.find(item => item.text === trimmed && item.tone === tone);
  if (existing) {
    toastState.items = [...toastState.items.filter(item => item.id !== existing.id), { ...existing, id: ++seq, duration }];
    return seq;
  }
  const id = ++seq;
  const next: ToastItem = { id, text: trimmed, tone, duration };
  toastState.items = [...toastState.items.slice(-(MAX_TOASTS - 1)), next];
  return id;
}

export function dismissToast(id: number) {
  toastState.items = toastState.items.filter(item => item.id !== id);
}

export function clearToasts() {
  toastState.items = [];
}
