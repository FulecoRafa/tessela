// Every app's notifications, from `provider:notifications`: reading them is
// `notifications.manage`, which the broker asks for once.
import { NotificationCard } from "@tessela/kit/components/NotificationCard";
import { Guarded } from "../status";

interface Notification {
  id: number;
  from: string;
  appName: string;
  summary: string;
  body: string;
  time: number;
}

const notifications = provider("notifications");

const age = (t: number) => {
  const m = Math.floor((Date.now() - t) / 60000);
  return m < 1 ? "agora" : m < 60 ? `${m} min` : `${Math.floor(m / 60)} h`;
};

export default function Notifications() {
  return (
    <Guarded
      provider={notifications}
      path="list"
      body={(list: Notification[]) =>
        list.length === 0
          ? <Label text="nenhuma notificação" size={12} color="$textMuted" />
          : (
            <Box direction="column" gap={8}>
              {list.slice(-4).reverse().map((n) => (
                <NotificationCard
                  key={String(n.id)}
                  icon="bell"
                  accent="purple"
                  title={[n.appName || n.from, n.summary].filter(Boolean).join(" · ")}
                  age={age(n.time)}
                  body={n.body}
                  lines={3}
                  width={256}
                  onClose={() => notifications.call("dismiss", { id: n.id }, (r) => r.ok || log(r.error))}
                />
              ))}
            </Box>
          )}
    />
  );
}
