# 0029 — Integração com o sistema: um provider por função, um backend por SO

Estado: aceita, implementada em parte. O crate [`tessela-dbus`](../../crates/tessela-dbus)
fala MPRIS, UPower, NetworkManager, `org.freedesktop.Notifications` e
StatusNotifierWatcher; seus testes rodam sobre conexões D-Bus ponto a ponto, sem daemon,
e passam no macOS. **Nada foi verificado contra um barramento de sessão Linux de
verdade:** a máquina Linux estava fora do ar; o código `cfg(linux)` só foi conferido pelo
compilador, numa checagem cruzada a partir do Mac. No macOS existem os backends de energia
(`pmset`), rede (`scutil`) e notificações (UserNotifications, só dentro de um bundle).

Complementa as ADRs [0022](0022-sdk-rust-e-servicos-num-processo.md) e
[0024](0024-ecossistema-broker-e-confinamento.md).

## Contexto

Um app de desktop quer saber o que está tocando, quanto resta de bateria, a que rede o
computador está ligado; quer mostrar uma notificação e ver os ícones da bandeja. Cada
sistema responde isso de um jeito, e cada um tem o seu mecanismo para um processo falar
com outro. Se o app falasse com esses mecanismos direto, cada app teria três backends,
pularia as permissões do broker e um app confinado nem conseguiria (o filtro do
confinamento não deixa abrir o barramento).

O Linux já tem, em D-Bus, quase tudo que o Tessela quer oferecer, e o que outros
programas do desktop esperam encontrar: um daemon de notificações, um watcher da bandeja.
Ocupar esses nomes sem cuidado quebra o desktop de quem já usa mako, dunst ou waybar.

## Decisão

### Um provider por função

Cada função é um provider oficial, e um app só vê o provider: `provider:media`,
`provider:power`, `provider:network`, `provider:notifications`, `provider:tray`
(e, pela ADR 0035, `provider:badges` e `provider:search`). O
provider escolhe o backend do sistema em que roda; o app não sabe qual é. Um sistema sem
backend para a função responde um provider que existe e diz `unsupported` no tópico
`status`, em vez de não existir: o widget mostra "indisponível" e não quebra.

As permissões são as de sempre (ADR 0024): o provider pergunta ao broker antes de ler um
tópico ou atender um método, e um app confinado pode pedir todas elas.

| provider | tópicos | métodos | permissões |
|---|---|---|---|
| `media` | `players`, `status` | `play`, `pause`, `playPause`, `next`, `previous` | `media.read` (Ver o que está tocando), `media.control` (Controlar a reprodução de mídia) |
| `power` | `battery`, `status` | — | `power.read` (Ver o estado da bateria) |
| `network` | `network`, `status` | — | `network.read` (Ver a rede a que você está conectado) |
| `notifications` | `list`, `status` | `post`, `dismiss`, `invoke` | `notifications.post` (Mostrar notificações), `notifications.manage` (Ler e responder às notificações de todos os apps) |
| `tray` | `items`, `status` | `activate`, `secondaryActivate` | `tray.read` (Ver os ícones da bandeja), `tray.activate` (Usar os ícones da bandeja de outros apps) |
| `badges` | `list`, `status` | — | `badges.read` (Ver contadores e progresso dos apps) — ADR 0035 |
| `search` | `providers`, `status` | `query`, `activate`, `launch` | `search.query` (Buscar nos outros apps o que você digita), `search.activate` (Abrir resultados de busca de outros apps) — ADR 0035 |

Ler um tópico (`get` ou `subscribe`) passa pela permissão do tópico: o SDK ganhou
tópicos guardados (`Service::guard`), que perguntam antes de responder.

### Um backend por SO

| função | Linux | macOS | Windows |
|---|---|---|---|
| chamar outro processo | D-Bus | XPC (confere a assinatura de código de quem chama) | COM e App Services |
| eventos difundidos | sinais D-Bus | `NSDistributedNotificationCenter` (qualquer processo da sessão observa) | eventos WinRT |
| ações de app | portais e intents do Tessela | App Intents e Atalhos | Windows App Actions (`Windows.AI.Actions`, `ActionRuntime`, manifesto JSON, ativação por COM ou URI, um token que prova que foi o Windows quem chamou) |
| segredos | Secret Service | Keychain | Credential Manager |
| elevação de privilégio | polkit | Authorization Services | UAC |
| notificações | `org.freedesktop.Notifications` | UserNotifications | notificações toast |
| mídia | MPRIS | Now Playing | SMTC |
| bandeja | StatusNotifierItem | `NSStatusItem` | ícones da área de notificação |

As Windows App Actions são o análogo mais próximo das intents do Tessela: um manifesto
declara a ação, o sistema ativa o app e prova com um token que a chamada veio dele. O
Windows fica só neste mapa; não há backend.

Segredos e elevação de privilégio não são desta ADR: `provider:secrets` é de outra
frente, e polkit fica para quando um provider precisar dele.

**Linux.** Tudo por D-Bus: MPRIS (`org.mpris.MediaPlayer2.*`) para mídia, UPower
(`DisplayDevice`) para bateria, NetworkManager para rede, e o Tessela como servidor de
`org.freedesktop.Notifications` e de `org.kde.StatusNotifierWatcher`.

**macOS.**
- *Notificações:* UserNotifications exige que o processo esteja num bundle com
  identificador (veja [`packaging/macos`](../../packaging/macos/README.md)). Fora de um
  bundle, o provider guarda e lista as notificações dos apps Tessela, e o tópico `status`
  diz que o sistema não as mostra.
- *Now Playing:* `MPNowPlayingInfoCenter` só publica o que o próprio processo toca. Ler o
  que outro app toca exige o framework privado MediaRemote, fechado a terceiros desde o
  macOS 15.4. Com API pública, não dá: `provider:media` no macOS diz `unsupported`.
- *Bandeja:* `NSStatusItem` só publica o próprio ícone; não há como ler os dos outros.
  `provider:tray` diz `unsupported`.
- *Energia e rede:* não estavam no pedido, mas têm saída legível sem permissão especial:
  `pmset -g batt` e `scutil --nwi`, lidos a cada poucos segundos.

### O Tessela fica em cima do D-Bus, não no lugar dele

O protocolo do Tessela continua em sockets Unix com JSON por linha (ADR 0022). O D-Bus é
um backend dos providers, nunca o transporte entre o app e o provider:

- **Identidade fraca no barramento de sessão.** Qualquer processo do usuário conecta e
  diz o nome que quiser; o barramento só garante o uid. O Tessela já sabe quem é o app
  (`TESSELA_APP`, definido pelo runner, e o sandbox no Linux).
- **O D-Bus não tem onde pôr a pergunta.** O roteamento do barramento entrega a mensagem
  ou não entrega; não há um ponto em que o broker pergunte ao usuário e segure a chamada.
  O provider oficial é esse ponto.
- **É mais pesado para fluxos grandes de patches.** Cada mensagem passa pelo daemon, com
  serialização tipada e cópia extra; os frames de uma superfície remota são JSON que o
  host aplica direto.
- **Não existe no macOS.** Um transporte só para o Linux obrigaria um segundo para o
  resto.

### O Tessela como servidor D-Bus

Um processo só, `tessela bridge`, ocupa os nomes do sistema. Ele inicia sob demanda,
como o broker (trava em `bridge.lock`, grupo de processos próprio), e serve aos
providers, em `$XDG_RUNTIME_DIR/tessela/bridge/`, os serviços `notifications` e `tray`.
Os providers `notifications` e `tray` de cada app são procuradores que conferem a
permissão e repassam ao bridge.

- **Nunca substitui um dono.** O bridge pede o nome com `DoNotQueue | AllowReplacement`,
  nunca com `ReplaceExisting`. Se mako, dunst ou waybar já tem o nome, o pedido volta
  `Exists`: o bridge registra um aviso com o dono (nome único, pid e executável) e não
  serve aquele nome. O tópico `status` diz `taken` e quem é o dono. Se outro programa
  tirar o nome do bridge depois (ele permite), o bridge para de servir e avisa.
- **Não mexe na configuração do usuário.** Nada do Hyprland, do waybar ou do mako é
  alterado; quem quer as notificações no Tessela fecha o daemon atual.
- **Bandeja sem watcher dono.** Com o watcher de outro programa, o bridge se registra
  nele como host (como `tessela-desktop` já faz). Sem watcher, o bridge é o watcher e o
  host.
- **O objeto existe antes do nome.** As interfaces entram na conexão
  (`Builder::serve_at`) antes de ela ficar pronta, e o nome só é pedido depois: quem
  chama logo que o nome aparece já encontra o objeto. Se o nome volta `Exists`, o bridge
  tira o objeto que serviria por ele.
- **No macOS,** o bridge mostra as notificações dos apps Tessela pelo UserNotifications
  quando roda de dentro de `Tessela.app`: o cliente procura o executável do bundle em
  `/Applications` e `~/Applications` antes do próprio, para que o sistema veja um só
  remetente, o Tessela, com um só pedido de autorização. O app que postou vai no
  subtítulo e agrupa as notificações (`threadIdentifier`).

### Quem chama pelo D-Bus é um chamador externo

Quem chama `Notify` ou `RegisterStatusNotifierItem` é um processo qualquer da sessão. O
nome que ele dá de si (`app_name`) é texto, não identidade. O bridge pergunta ao
barramento o pid de quem chamou (`GetConnectionUnixProcessID`) e pergunta ao sistema de
que app ele é ([0035](0035-sidecars-e-catalogo.md#identidade-o-escopo-do-systemd-e-o-flatpak-info)):

- dentro de um Flatpak (`/proc/<pid>/root/.flatpak-info`), o app vira `flatpak:<id>`;
- num escopo de app do systemd (`app-<lançador>-<id>-*.scope`, de quem quer que o
  tenha lançado: GNOME, KDE, `tessela open`), vira `desktop:<id>`;
- senão, `dbus:<executável>` (`/proc/<pid>/exe`), ou o nome único da conexão se não
  houver pid.

O broker trata esse nome como um app não instalado, ou seja, confinado: pergunta ao
usuário e guarda a resposta para aquele nome. Os dois primeiros não mudam quando o app
se atualiza ou, no caso de um AppImage, é montado noutro caminho. Um escopo
`app-tessela-<id>` não faz do chamador o app instalado: ele continua `desktop:<id>`.

- `Notify` responde o id na hora (o protocolo não espera) e só então pergunta. Uma
  resposta negativa fecha a notificação com o motivo 4 (`NotificationClosed`), como se o
  servidor a tivesse descartado.
- Um ícone de bandeja aparece sem perguntar, marcado com a identidade fraca de quem o
  registrou: o ícone é o próprio programa pedindo para ser visto, e ativá-lo é um clique
  do usuário numa superfície confiável. Usar o ícone de outro app a partir de um app
  Tessela passa por `tray.activate`.

### Introspecção no devtools

`tessela devtools introspect [provider]` lista, como o `busctl introspect`, os tópicos e
métodos de cada provider de uma execução, com a permissão de cada um quando o provider é
oficial.

### Widgets

O exemplo [`examples/system`](../../examples/system) oferece widgets de mídia, bateria,
rede, notificações e bandeja; a barra de [`examples/sidebar`](../../examples/sidebar) os
mostra pelo registro, como os de qualquer app.

## Validação

- Os testes de `tessela-dbus` sobem uma conexão ponto a ponto sobre um par de sockets,
  sem daemon: um lado serve as interfaces de mentira (um player MPRIS, um UPower, um
  NetworkManager, um `org.freedesktop.DBus` que responde ao pedido de nome) e o outro lado
  é o código real.
- Um teste opcional sobe o `dbus-daemon` (o do Homebrew, no macOS) quando ele está no
  PATH: um "mako" de mentira ocupa `org.freedesktop.Notifications` e o bridge fica de fora.
- Os widgets renderizam sem janela na barra, verificados pelo CLI do devtools no macOS:
  `tessela run examples/sidebar --headless --devtools` com `examples/system` em
  `TESSELA_APPS`. Sem janela não há onde perguntar, e o broker recusa as cinco leituras
  ("nothing to ask with"); os widgets mostram "precisa da sua permissão", e os de mídia e
  bandeja, que leem `status` sem permissão, mostram `unsupported`. Com um observador
  ligado ao broker (`{"op":"watch"}`), as cinco perguntas ficaram pendentes,
  `tessela permissions decide <id> once` as liberou, e `devtools tree bar` mostrou a
  bateria, o Wi-Fi e uma notificação postada pelo bridge. `devtools introspect` listou os
  serviços da barra e os do bridge, e com `--project system.widget-battery` os do
  processo de um widget.
- O código só de Linux é conferido do Mac com `cargo check --target
  x86_64-unknown-linux-gnu -p tessela-cli --no-default-features`, com o `zig cc` como
  compilador C dos crates `-sys`. Isso só confere tipos: nada liga nem roda.
- O bridge foi exercitado no macOS por um script: postar, listar, dispensar, e uma
  segunda instância que sai ao ver a trava. O caminho do UserNotifications dentro de um
  bundle só foi compilado; rodá-lo pediria a autorização de notificações no Mac.

## Consequências

- Um app escreve um widget de bateria sem saber de UPower, `pmset` ou Windows.
- O bridge é mais um processo singleton; ele não tem estado em disco, e as notificações
  somem quando ele para.
- No macOS sem bundle, o Tessela não mostra notificações no sistema; só a sua barra as
  vê.

## Em aberto

- **Nada foi rodado num barramento de sessão Linux.** Os protocolos estão testados ponto
  a ponto, mas a descoberta de players, os sinais de `PropertiesChanged` vindos de
  programas reais e o comportamento com mako, dunst e waybar ao lado precisam de uma
  sessão de verdade.
- **Revogar não fecha uma assinatura já aberta** nos providers oficiais: a permissão é
  conferida a cada `get` e `subscribe`, mas uma revogação só vale na próxima.
- **Bluetooth (BlueZ)** ficou de fora.
- **Componentes.** Nenhum componente novo foi preciso: os widgets usam os do kit
  (`MediaPlayer`, `NotificationCard`, `Meter`, `Icon`), que já têm capa (`Image`) e linha
  de progresso (`Slider`). Falta ao provider, não ao vocabulário, a posição da faixa: o
  MPRIS não a manda com os metadados (`Position` não emite `PropertiesChanged`), e a
  linha fica parada no começo até o provider ler `Position` e publicar com a hora.
- **Ações e cliques de volta ao app Tessela.** Uma notificação que veio pelo D-Bus
  devolve a ação a quem a postou (`ActionInvoked`). Uma postada por um app Tessela (por
  `post`) não tem caminho de volta: `invoke` não chega ao app, nem no Linux nem no
  macOS (onde a resposta do clique iria ao delegate do `UNUserNotificationCenter`, que o
  bridge não tem). Pede um tópico ou um intent por app no provider.
- **Identidade do bridge no macOS.** Fora de `Tessela.app` o sistema não mostra nada, e o
  `status` diz isso. Um `tessela` de desenvolvimento ao lado de um `Tessela.app`
  instalado usa o bridge do bundle, que pode ser de outra versão.
- **Pré-autorizar sem prompt.** `grant` no broker exige um escopo, então uma permissão sem
  escopo (todas as desta ADR) só se dá respondendo a uma pergunta. Para testes sem janela
  isso pede um observador do broker.
- **Now Playing no macOS** só com API pública que leia outros apps, se um dia houver.
- **Windows** é só o mapa acima.
