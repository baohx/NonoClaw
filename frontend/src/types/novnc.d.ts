declare module "@novnc/novnc" {
  export default class RFB {
    constructor(
      target: HTMLElement,
      urlOrChannel: string,
      options?: {
        shared?: boolean;
        credentials?: { password: string };
        repeaterID?: string;
        wsProtocols?: string[];
      },
    );
    disconnect(): void;
    sendCredentials(credentials: { password: string }): void;
    sendKey(keysym: number, code: string, down: boolean): void;
    focus(): void;
    blur(): void;
    clipboardPasteFrom(localText: string): void;
    scaleViewport: boolean;
    resizeSession: boolean;
    showDotCursor: boolean;
    viewOnly: boolean;
    localCursor: boolean;
    background: string;
    qualityLevel: number;
    compressionLevel: number;
    addEventListener(
      type: "connect" | "disconnect" | "credentialsrequired" | "securityfailure" | "clipboard" | "bell" | "desktopname",
      listener: (event: CustomEvent) => void,
    ): void;
    removeEventListener(
      type: "connect" | "disconnect" | "credentialsrequired" | "securityfailure" | "clipboard" | "bell" | "desktopname",
      listener: (event: CustomEvent) => void,
    ): void;
  }
}
