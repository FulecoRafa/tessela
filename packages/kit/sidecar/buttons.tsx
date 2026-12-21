// The items as buttons: the app's own actions, in one click.
import { ActionButton } from "../components/ActionButton";
import { activate, colorOf, Sourced, text, titleOf } from "./shared";

export default function Buttons() {
  return (
    <Sourced
      body={(d) => (
        <Box direction="column" gap={6}>
          {titleOf(d) ? <Label text={titleOf(d)} size={12} color="$textMuted" /> : null}
          <Box gap={6} wrap>
            {d.items.slice(0, 12).map((item, i) => (
              <ActionButton key={String(i)} label={text(item.title)} accent={colorOf(item.color, "$text")} onClick={activate(i)} />
            ))}
          </Box>
        </Box>
      )}
    />
  );
}
