/// <reference types="vite/client" />

interface ImportMetaEnv {
  /** Base URL of the Veytor API. Unset means the app's own origin (spec section 8 rule 2). */
  readonly VITE_API_BASE_URL?: string;
}

interface ImportMeta {
  readonly env: ImportMetaEnv;
}
