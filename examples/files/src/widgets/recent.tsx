// Recent folders, for a sidebar. Runs in this app's process; the host only
// draws it.
import { ListRow } from "@tessela/kit/components/ListRow";
import * as files from "../data/files";

export default function Recent() {
  return (
    <Box direction="column" gap={2}>
      {() =>
        files.recent().slice(0, 5).map((path) => (
          <ListRow
            key={path}
            title={path.split("/").pop() ?? path}
            subtitle={path}
            icon="folder"
            height={36}
            onClick={intent("open-folder", { path })}
          />
        ))
      }
    </Box>
  );
}
