import { version } from "../../../package.json";

/**
 * Application version inlined at build time from the root `package.json`.
 * The release recipe bumps it together with `tauri.conf.json` and the Cargo
 * manifests, so it always matches the packaged application version without
 * a runtime IPC permission.
 */
export const appVersion: string = version;
