// Recent folders, for a sidebar. Runs in this app's process; the host only
// draws it.
import { ListRow } from "@tessela/kit/components/ListRow";
import { shown } from "@tessela/kit/lib/format";
import * as files from "../data/files";

export default function Recent() {
  return (
    <Box direction="column" gap={2}>
      {() =>
        files.recent().slice(0, 5).map((path) => (
          <ListRow
            key={path}
            title={shown(path.split("/").pop() ?? path)}
            subtitle={shown(path)}
            icon="folder"
            height={36}
            onClick={intent("open-folder", { path })}
          />
        ))
      }
    </Box>
  );
}
