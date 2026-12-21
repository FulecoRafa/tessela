// A number and what it counts: unread messages, open pull requests.
import { Sourced, text, titleOf } from "./shared";

const number = (n: number) => (Number.isInteger(n) ? String(n) : n.toFixed(1));

export default function Count() {
  return (
    <Sourced
      body={(d) => (
        <Box gap={10} align="center">
          <Label text={d.count === undefined ? "–" : number(d.count)} size={28} color={d.urgent ? "$red" : "$textBright"} />
          <Box direction="column" gap={1} grow>
            <Label text={titleOf(d)} size={12} color="$text" />
            {d.text ? <Label text={text(d.text)} size={11} color="$textFaint" wrap lines={2} /> : null}
          </Box>
        </Box>
      )}
    />
  );
}
