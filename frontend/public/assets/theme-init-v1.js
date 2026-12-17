// Apply the saved palette before the first paint, even if CDN scripts are slow.
try {
  if (localStorage.getItem("nonoclaw.theme") === "light") {
    document.documentElement.dataset.colorScheme = "light";
    document.querySelector('meta[name="theme-color"]').content = "#ffffff";
  }
} catch { /* Use the default dark palette if storage is unavailable. */ }
