import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";

export type Status = "none" | "downloaded" | "update";

export interface Settings {
  logged_in: boolean;
  download_dir: string;
  parallel: number;
  extract: boolean;
  cleanup: boolean;
  by_creator: boolean;
  check_on_launch: boolean;
  skip_engines: string[];
  skip_types: string;
}

export interface UploadFile {
  id: number;
  filename: string;
  display_name: string | null;
  size: number | null;
  downloaded: boolean;
  skipped: boolean;
  filtered: boolean;
}

export interface Game {
  game_id: number;
  key_id: number;
  title: string;
  creator: string;
  classification: string;
  cover_url: string | null;
  url: string | null;
  platforms: string[];
  status: Status;
}

export interface Progress {
  game_id: number;
  upload_id: number;
  filename: string;
  received: number;
  total: number;
  state: "queued" | "found" | "downloading" | "extracting" | "done" | "skipped" | "error" | "cancelled";
  error: string | null;
}

export interface Junk {
  upload_id: number;
  game_id: number;
  filename: string;
  whole: boolean;
  files: number;
  bytes: number;
  paths: string[];
}

export const getSettings = () => invoke<Settings>("get_settings");
export const saveSettings = ({ logged_in: _, ...input }: Settings) => invoke<void>("save_settings", { input });
export const login = () => invoke<void>("login");
export const setApiKey = (key: string) => invoke<void>("set_api_key", { key });
export const logout = () => invoke<void>("logout");
export const cachedLibrary = () => invoke<Game[]>("cached_library");
export const library = () => invoke<Game[]>("library");
export const uploads = (g: Game) => invoke<UploadFile[]>("uploads", { item: g });
export const setSkipped = (f: UploadFile) => invoke<void>("set_skipped", { uploadId: f.id, skipped: f.skipped, filtered: f.filtered });
export const cancel = (list: Progress[]) => invoke<void>("cancel", { ids: list.map((p) => [p.game_id, p.upload_id]) });
export const findJunk = () => invoke<Junk[]>("find_junk");
export const deleteJunk = (uploadIds: number[]) => invoke<void>("delete_junk", { uploadIds });
export const openFolder = (gameId: number) => invoke<void>("open_folder", { gameId });
export const checkUpdates = (items: Game[]) => invoke<Record<string, Status>>("check_updates", { items });
export const download = (items: Game[]) => invoke<void>("download", { items });
export const onProgress = (cb: (p: Progress) => void): Promise<UnlistenFn> =>
  listen<Progress>("download-progress", (e) => cb(e.payload));
