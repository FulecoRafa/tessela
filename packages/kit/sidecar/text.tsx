// A line and what more there is to say: the weather, a status, xbar's title.
import { Sourced, text, titleOf } from "./shared";

export default function Text() {
  return (
    <Sourced
      body={(d) => (
        <Box direction="column" gap={4}>
          <Label text={titleOf(d)} size={14} color={d.urgent ? "$red" : "$textBright"} wrap lines={2} />
          {d.text ? <Label text={text(d.text)} size={12} color="$textMuted" wrap lines={6} /> : null}
        </Box>
      )}
    />
  );
}
