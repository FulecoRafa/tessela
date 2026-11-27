// What is playing, from `provider:media`, in the kit's player.
import { MediaPlayer, type Track } from "@tessela/kit/components/MediaPlayer";
import { Guarded } from "../status";

interface Player {
  bus: string;
  identity: string;
  status: string;
  title: string;
  artist: string;
  album: string;
  artUrl: string;
  length: number | null;
}

const media = provider("media");
const chosen = signal("");

const track = (p: Player): Track => ({
  instance: p.bus,
  identity: p.identity,
  title: p.title,
  artist: p.artist,
  album: p.album,
  art: p.artUrl.startsWith("file://") ? p.artUrl.slice(7) : p.artUrl,
  playing: p.status === "playing",
  // MPRIS sends no position with the metadata: the line stays at the start.
  position: 0,
  at: Date.now(),
  rate: 0,
  length: (p.length ?? 0) / 1e6,
});

const control = (method: string) => () => media.call(method, chosen() ? { bus: chosen() } : {}, (r) => r.ok || log(r.error));

export default function Media() {
  return (
    <Guarded
      provider={media}
      path="players"
      body={(players: Player[]) => {
        const current = players.find((p) => p.bus === chosen()) ?? players.find((p) => p.status === "playing") ?? players[0];
        return (
          <MediaPlayer
            track={() => (current ? track(current) : null)}
            layout="wide"
            width={256}
            onPlayPause={control("playPause")}
            onNext={control("next")}
            onPrevious={control("previous")}
            onSeek={() => {}}
            players={() => players.map((p) => ({ instance: p.bus, identity: p.identity, playing: p.status === "playing" }))}
            onChoose={(bus) => chosen.set(bus)}
          />
        );
      }}
    />
  );
}
