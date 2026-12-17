declare global {
  interface Window {
    nonoDesktop?: {
      settings(): Promise<void>;
      wiki(): Promise<string | undefined>;
    };
  }
}

export async function openDesktop(action: "wiki" | "settings") {
  try {
    const note = await window.nonoDesktop?.[action]();
    if (note) window.alert(note);
  } catch (error) {
    window.alert(error instanceof Error ? error.message : "请检查桌面端安装。");
  }
}
