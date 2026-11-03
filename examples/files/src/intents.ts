// Intents of this app, by the name in tessela.toml.
import { go } from "./window";

export function openFolder({ path }: { path: string }) {
  go(path);
}
