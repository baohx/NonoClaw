import { useSyncExternalStore } from "react";

type Theme = "dark" | "light";
const key = "nonoclaw.theme";
const listeners = new Set<() => void>();

function current(): Theme {
  return document.documentElement.dataset.colorScheme === "light" ? "light" : "dark";
}

function apply(theme: Theme) {
  document.documentElement.dataset.colorScheme = theme;
  document.querySelector('meta[name="theme-color"]')?.setAttribute("content",
    theme === "light" ? "#ffffff" : "#212121");
  listeners.forEach(notify => notify());
}

export function toggleTheme() {
  const theme = current() === "light" ? "dark" : "light";
  apply(theme);
  try {
    localStorage.setItem(key, theme);
  } catch { /* The switch still works with storage disabled. */ }
}

function subscribe(notify: () => void) {
  listeners.add(notify);
  return () => { listeners.delete(notify); };
}

export function useTheme() {
  return useSyncExternalStore(subscribe, current);
}

window.addEventListener("storage", event => {
  if (event.key === key || event.key === null) apply(event.newValue === "light" ? "light" : "dark");
});
