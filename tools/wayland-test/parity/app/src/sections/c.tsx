// Front C: Slider, Ring, Image and fonts.
import type { Log } from "../log";

export function SectionC(p: { log: Log }) {
  const { on } = p.log;
  const vol = signal(0.3);
  const seek = signal(0.6);
  return (
    <Box key="c" direction="column" gap={10} padding={10} bg="$raised" radius={8}>
      <Label text="C · slider" size={13} weight="semibold" color="$textMuted" />
      <Box key="c-slider-host" width={400} direction="column" gap={8}>
        <Slider key="c-slider" value={vol} step={0.1}
          onChange={(e) => { vol.set(e.value); on("c-slider", "change")(e); }}
          onCommit={on("c-slider", "commit")} />
        <Slider key="c-slider-styled" value={seek} width={300} thickness={10} color="$orange" track="$track"
          onChange={(e) => { seek.set(e.value); on("c-slider-styled", "change")(e); }}
          onCommit={on("c-slider-styled", "commit")} />
        <Slider key="c-slider-wave" value={0.4} width="50%" wave={3} wavelength={20} speed={0} color="$green" />
        <Slider key="c-slider-rate" value={0} rate={0} at={0} width={200} />
      </Box>
      <Label key="c-slider-echo" text={() => `vol=${Math.round(vol() * 100)} seek=${Math.round(seek() * 100)}`} />

      <Label text="C · ring" size={13} weight="semibold" color="$textMuted" />
      <Row key="c-rings" gap={10}>
        <Ring key="c-ring-0" value={0} size={32} />
        <Ring key="c-ring-half" value={0.5} size={40} thickness={6} color="$cyan" track="$track" />
        <Ring key="c-ring-full" value={1} size={48} color="$red">
          <Label key="c-ring-child" text="1" size={12} />
        </Ring>
      </Row>

      <Label text="C · image and fonts" size={13} weight="semibold" color="$textMuted" />
      <Box key="c-images" direction="row" gap={10} align="center">
        <Image key="c-img-svg" src="asset:assets/shape.svg" size={48} />
        <Image key="c-img-png" src="asset:assets/dot.png" size={48} radius={8} fit="cover" />
        <Image key="c-img-contain" src="asset:assets/wide.svg" size={48} fit="contain" opacity={0.6} />
        <Image key="c-img-cover" src="asset:assets/wide.svg" size={48} fit="cover" radius={24} />
        <Image key="c-img-icon" src="icon:battery" size={24} />
        <Image key="c-img-missing" src="asset:assets/none.png" size={24} />
        <Label key="c-font-icon" text={""} font="Phosphor-Fill" size={24} />
        <Label key="c-font-missing" text="fonte ausente" font="NoSuchFont Sans" />
        <Label key="c-font-mono" text="monospace 0O1lI" font="monospace" size={14} />
      </Box>
    </Box>
  );
}
