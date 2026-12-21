// How far something is: a download, a build, a quota.
import { Meter } from "../components/Meter";
import { Sourced, text, titleOf } from "./shared";

export default function Progress() {
  return (
    <Sourced
      body={(d) => (
        <Box direction="column" gap={6}>
          <Box gap={8} align="center">
            <Label text={titleOf(d)} size={12} color="$text" />
            <Box grow />
            <Label text={d.progress === undefined ? "–" : `${Math.round(d.progress * 100)}%`} size={12} color="$textBright" />
          </Box>
          <Meter value={d.progress ?? 0} accent={d.urgent ? "$red" : "$green"} thickness={6} />
          {d.text ? <Label text={text(d.text)} size={11} color="$textFaint" wrap lines={2} /> : null}
        </Box>
      )}
    />
  );
}
