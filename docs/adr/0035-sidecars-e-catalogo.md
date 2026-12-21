# 0035 — Apps de fora: o que o desktop já publica, sidecars e um catálogo

Estado: proposta. As fases 1 (identidade) e 2 (camada 1) estão implementadas e
foram conferidas numa VM Fedora 44 em 2026-12-21. O resto do que se diz aqui sobre systemd, Flatpak,
xdg-desktop-portal e os protocolos D-Bus vem da documentação deles e precisa ser
conferido no Linux (veja [Validação](#validação)).

Complementa as ADRs [0024](0024-ecossistema-broker-e-confinamento.md),
[0027](0027-apps-externos.md) e [0029](0029-integracao-com-o-sistema.md).

## Contexto

Quase ninguém vai escrever um app só para o Tessela. Quem faz um app de desktop
publica para Flatpak, AppImage, os pacotes das distros, e escreve em GTK, Qt,
Electron, Tauri ou para o terminal. Se o Tessela só integra o que nasce dentro
dele, o lançador, os widgets e os intents ficam vazios dos programas que o usuário
de fato usa.

A ADR 0027 abriu a porta para um app de fora, mas pede trabalho do autor: um
`tessela.toml` com `[native]`, um serviço escrito com o SDK e o binário
reconhecido pelo caminho. Isso serve ao Fuchico, que quer o Tessela. Não serve ao
Telegram, ao `gh` nem ao Obsidian, que não sabem que o Tessela existe.

Um empacotador que transforma qualquer binário num app Tessela não existe: um
widget precisa de dados e de alguém que saiba o que eles significam, e um binário
não diz nenhuma das duas coisas. O que existe é o que o app já publica pelos
padrões do desktop e o que um terceiro sabe sobre ele. Esta ADR usa os dois.

Hoje o Tessela já lê os `.desktop` (`crates/tessela-desktop/src/apps.rs`) e, pela
ADR 0029, a bandeja (StatusNotifierItem e dbusmenu), o MPRIS e as notificações.
Quem chama pelo D-Bus vira `dbus:<executável>`, um app não instalado.

## Decisão

São três camadas. Cada uma vale sem a seguinte.

1. **O que todo app já publica.** O Tessela lê os padrões freedesktop e não pede
   nada a ninguém.
2. **Sidecars.** Um app Tessela pequeno, ao lado de um app instalado, que diz o
   que o desktop não diz: de onde vêm os dados de um widget, que intents o app
   tem. Quem escreve pode ser o autor do app ou qualquer outra pessoa.
3. **Um catálogo de sidecars**, que sugere integrações a partir do que está
   instalado, inclusive programas de terminal.

Para o autor que quer ir além, o protocolo de serviços já é JSON por linha num
socket Unix (ADR 0022), com SDKs em Rust e em Go. Faltam um em JS/TS, para
Electron e Tauri, e uma biblioteca C, para o resto. Cada um traz o equivalente a
`platform::detect()`: se o Tessela existe, use-o; se não, faça à mão.

### Camada 1: o que o desktop já publica

| O app publica | No Tessela | Hoje |
|---|---|---|
| `.desktop`: nome, ícone, `Exec` | entrada no lançador | existe |
| ícone de bandeja (StatusNotifierItem, dbusmenu) | widget de bandeja | existe (0029) |
| MPRIS | widget de mídia | existe (0029) |
| `org.freedesktop.Notifications` | notificações | existe (0029) |
| `[Desktop Action …]` do `.desktop` | ações no lançador, intents | existe (fase 2) |
| `MimeType` e `x-scheme-handler/*` | intents "abrir com" e "abrir link" | existe (fase 2) |
| `DBusActivatable=true` (`org.freedesktop.Application.ActivateAction`) | intents | existe (fase 2) |
| provedores de busca do GNOME (`SearchProvider2`) e do KDE (`org.kde.krunner1`) | resultados no farol | existe (`provider:search`) |
| `com.canonical.Unity.LauncherEntry` (contador, progresso, urgência; Electron, Telegram, Firefox) | contador e progresso no lançador e na barra | existe (`provider:badges`, na barra) |
| pedidos aos portais XDG | prompt de permissão, tema e atalhos pelo Tessela | falta (abaixo) |

Para cada `.desktop` sem sidecar, o registro monta um **app implícito**: o id é o
do `.desktop`, e os intents são as ações, os tipos e os esquemas declarados. Ele
não tem widgets nem nível próprio: invocar um intent é lançar o app, que já pede
`apps:launch`. Do farol, por um gesto do usuário, não há pergunta; de outro app,
vale `intent:<app>/<nome>` (0024).

As ações exportadas por apps GTK em `org.gtk.Actions` ficam fora: muitas são
internas, e não há como saber quais fazem sentido fora da janela. Um sidecar pode
escolher as que quer.

### Identidade: o escopo do systemd e o `.flatpak-info`

A 0027 reconhece o app pelo caminho do executável. Para apps de fora isso falha:
o Electron roda em vários processos, um Flatpak roda dentro do bwrap e um
AppImage é montado num caminho novo a cada execução.

- **`tessela open` inicia o app num escopo** do systemd de usuário chamado
  `app-tessela-<id>-<pid>.scope`, a convenção freedesktop para apps lançados por
  um ambiente de desktop (`StartTransientUnit` com `PIDs` e
  `CollectMode=inactive-or-failed`; o comando espera o `JobRemoved` antes do
  `exec`). `<id>` é o `id` do manifesto, ou o nome, com os hífens escapados
  (`\x2d`), como o systemd escapa. Os filhos do app herdam o escopo.
- **O broker e o bridge identificam um pid pelo cgroup** (`/proc/<pid>/cgroup`,
  a linha `0::` do cgroup v2). Um pid num escopo `app-[<lançador>-]<id>-<aleatório>.scope`
  ou num serviço `app-[<lançador>-]<id>[@<aleatório>].service` é do app `<id>`,
  venha de quem lançou (o Tessela, o GNOME, o KDE). A parte aleatória não tem
  ponto, o que separa `app-gnome-org.x.Y.scope` (inválido) de um app `gnome`.
  - O bridge chama esse processo de `desktop:<id>` (e o de um Flatpak de
    `flatpak:<id>`).
  - O broker só aceita como app nativo instalado o escopo de lançador
    `tessela`, e só quando o executável não decide sozinho
    ([0027](0027-apps-externos.md)).
- **Um processo de Flatpak é identificado por `/proc/<pid>/root/.flatpak-info`**,
  como os portais fazem. Isso o processo não consegue falsificar de dentro do
  sandbox.
- **O caminho do executável continua** como último recurso, para quem não tem
  escopo.

Com isso, o ícone de bandeja e as notificações de um app instalado saem com o
nome dele, e não `dbus:/usr/lib/electron/electron`. No macOS nada muda: vale o
caminho do 0027.

### Camada 2: sidecars

Um sidecar é uma pasta com um `tessela.toml`. A seção `[native]` ganha, além de
`binary`, duas formas de apontar para o app:

```toml
name = "telegram"
id = "org.telegram.desktop"
trust = "trusted"

[native]
desktop = "org.telegram.desktop"   # o .desktop instalado; lança pelo Exec dele
# flatpak = "org.telegram.desktop" # ou um Flatpak: flatpak run <id>

[[intents]]
name = "open-chat"
title = "Abrir conversa"
params = { user = "string" }
open = "tg://resolve?domain={user}"   # um esquema que o app já trata

[[widgets]]
name = "unread"
title = "Telegram"
template = "count"
source = { badge = true }             # o contador que o app publica (LauncherEntry)
```

Um widget de sidecar não tem código próprio. Ele usa um **modelo** do Tessela
(`count`, `list`, `progress`, `buttons`, `text`), desenhado como qualquer widget.
Os dados chegam por uma **fonte**:

| Fonte | O que lê | Limite |
|---|---|---|
| `badge` | contador e progresso do LauncherEntry | só os do próprio app |
| `dbus` | uma propriedade ou um sinal | só nomes D-Bus cujo dono é um processo do próprio app (pelo cgroup ou pelo Flatpak) |
| `file` | um JSON ou texto, observado | só dentro das pastas declaradas; só leitura |
| `command` | a saída de um comando, a cada `every` ou ao clicar | veja abaixo |

Quem quer mais do que os modelos escreve o widget em `.tes` ou TSX, como hoje, e
o sidecar vira um app Tessela comum.

**Uma fonte `command` executa código.** Ela roda o programa do próprio usuário,
sem shell, com argumentos fixos no manifesto; os parâmetros de um intent só
preenchem lugares marcados (`{user}`), como argumentos inteiros. No Linux, roda
num Landlock com as pastas que o sidecar declara (`reads`, `writes`) e rede só se
declarada (`net = true`), como um app confinado. Aceita também a saída no formato
do xbar/Argos, que já tem milhares de scripts escritos.

**O nível de um sidecar:**

- **Sem `command`,** é confinado: só lê o que o app publica.
- **Com `command`,** é confiável e passa pela pergunta `trust.run` (0024), que
  mostra os comandos exatos.
- **Um Flatpak** é confinado pelo Flatpak, mas só se as permissões dele não
  anularem o sandbox (`--filesystem=host` ou `home`, `--socket=session-bus`,
  `--talk-name=org.freedesktop.Flatpak`). Com qualquer uma delas, é confiável.
  A lista exata fica para o spike.

**Onde o sidecar mora.**

- No pacote do próprio app: `/usr/share/tessela/apps/<id>/` num pacote de
  distro, `files/share/tessela/apps/<id>/` num Flatpak. O Flatpak só exporta
  algumas pastas, então o Tessela lê essa direto da instalação
  (`<instalação>/app/<id>/current/active/files/`).
- No catálogo (abaixo), instalado em `~/.local/share/tessela/apps/<id>/`.
- Gerado na hora: `tessela wrap <desktop-id | flatpak-id | caminho.AppImage>` lê
  o `.desktop` e o AppStream e escreve um sidecar mínimo (nome, ícone,
  lançamento, intents da camada 1) para o usuário completar.

**O lançador.** O farol lança por `tessela open` todo app que tem sidecar. O
Tessela não reescreve o `.desktop` do usuário. Quem quiser que outros lançadores
também passem pelo Tessela pede isso explicitamente (`tessela wrap
--shadow-desktop`), que cria uma cópia em `~/.local/share/applications/` e a
remove na desinstalação.

### Programas de terminal

Um programa de terminal raramente tem `.desktop`. Um sidecar o aponta pelo nome
do executável no `PATH`:

```toml
name = "gh"
id = "cli.github.gh"
trust = "trusted"

[native]
command = "gh"           # procurado no PATH
terminal = false         # true para TUIs (lazygit, btop): abre num terminal

[[widgets]]
name = "prs"
title = "Meus PRs"
template = "list"
source = { command = ["gh", "pr", "list", "--author", "@me", "--json", "title,url"],
           every = "5m", reads = ["~/.config/gh"], net = true }
on_item = { open = "{url}" }

[[intents]]
name = "new-issue"
title = "Abrir issue no GitHub"
run = ["gh", "issue", "create", "--web"]
```

- **TUIs no lançador:** `terminal = true` lança pelo terminal padrão, segundo a
  especificação `xdg-terminal-exec`. Sem ela, usa a lista de terminais que o
  Tessela conhece.
- **Contribuições de busca:** uma fonte `command` também pode alimentar a busca
  do farol (as senhas do `pass` por nome, as pastas do `zoxide`), com o mesmo
  limite e o mesmo nível.

### Camada 3: o catálogo

O catálogo é um repositório de sidecars revisados, como o Flathub ou um tap do
Homebrew. Para o Tessela, ele é uma pasta ou uma URL HTTPS com três coisas:

- `index.json`, uma entrada por sidecar;
- `index.json.minisig`, a assinatura do índice pelo minisign;
- `<id>/<arquivo>`, o manifesto e as imagens de cada um.

```json
{ "catalog": 1,
  "sidecars": [
    { "id": "cli.github.gh", "title": "GitHub CLI", "version": "3",
      "match": { "path": "gh" }, "trust": "trusted",
      "offers": ["widget: Meus PRs", "intent: Abrir issue"],
      "files": { "tessela.toml": "<sha256>" } } ] }
```

Regras de uma entrada:

- **`match`** tem uma chave só: `desktop`, `flatpak` ou `path`.
  - Num sidecar de `desktop` ou `flatpak`, o id é o mesmo da chave.
- **`trust`** é `confined` ou `trusted`, nunca `system`.
- **`files`** traz só o `tessela.toml` e imagens `.svg` ou `.png`, cada um com o seu SHA-256.

Uma entrada que foge disso, ou que repete um id, é descartada e as outras
continuam valendo. Um índice de formato mais novo (`catalog` > 1) é recusado
inteiro.

**De onde vêm os catálogos.**

- **Cada catálogo é um arquivo** `tessela/catalogs/<nome>.toml` com `url` e
  `key` (a chave pública do minisign). Fica nas pastas de dados, a do usuário
  primeiro, e o primeiro nome achado vale.
  - O oficial viria instalado pelo sistema.
  - `tessela catalog add <nome> <url> <chave>` acrescenta um do usuário, e
    `remove` o tira.
- **O índice baixado fica em** `~/.cache/tessela/catalogs/<nome>/`.
  - A assinatura é conferida ao baixar e de novo a cada leitura.
  - A assinatura é gravada por último: um índice novo sem ela não vale, e o
    antigo continua.
  - O provider `registry` baixa de novo os índices com mais de um dia, numa
    thread. Se falhar, só tenta de novo uma hora depois.
  - `tessela catalog refresh` baixa na hora.

**Como sugere.**

- **O Tessela baixa o índice inteiro e compara aqui.** A lista do que está
  instalado nunca sai do computador.
- **As chaves de comparação** são o id do `.desktop`, o id Flatpak e o nome do
  executável no `PATH`. O Tessela não executa nenhum programa para descobrir o
  que é (`--version` de tudo no `PATH` seria rodar código qualquer). Um sidecar
  que depende da versão só a confere depois de instalado.
- **O registro publica o tópico `suggestions`.** Cada item é
  `{ catalog, id, title, version, match, trust, offers }`, e o tópico é
  refeito a cada varredura do registro. Uma sugestão sai da lista quando:
  - o app já tem sidecar, do catálogo ou não, ou já é um app Tessela;
  - o usuário a dispensou;
  - outro catálogo já sugeriu o mesmo id;
  - um sidecar de `command` já usa aquele programa.

  A entrada escondida (`NoDisplay`, `Hidden`) não conta como instalada.
- **O farol mostra a sugestão como uma linha discreta**, na seção de
  aplicativos, achada pelo nome do app a que serve:
  - o texto é "Integração: GitHub CLI", com o que oferece embaixo;
  - Enter abre `tessela catalog install --wait <id>` num terminal;
  - Ctrl+D ("não sugerir") a dispensa.

  A aba "Integrações" do Settings fica para quando houver Settings.
- **Nada é instalado sem o usuário pedir.**

**A instalação.**

- **O usuário vê, antes de dizer sim:**
  - o nível;
  - os comandos;
  - as pastas que lê e as que escreve;
  - os nomes no barramento de sessão;
  - se usa a rede.

  Tudo isso sai do manifesto baixado, não do que o índice diz.
- **Sem terminal**, `install` não instala nada, a menos que se passe `--yes`.
- **Cada arquivo baixado é conferido** com o SHA-256 do índice assinado. Um
  arquivo trocado depois da revisão é recusado.
- **O manifesto precisa concordar com a entrada:**
  - o mesmo id;
  - o mesmo `match`;
  - o mesmo nível;
  - nada de código: nem superfícies, nem plugins, nem provider, nem imports,
    nem temas;
  - todo widget usa um modelo.
- **Ele é posto onde o `tessela wrap` poria**, em
  `~/.local/share/tessela/apps/<nome>/`.
  - Ao lado fica `.catalog.json`, com o catálogo, o id, a versão e o hash de
    cada arquivo.
  - A troca é atômica: a pasta nova entra e a velha sai.
  - Uma pasta que já existe sem esse registro, ou com o nome de outro app
    instalado, é recusada.
- **Num sidecar confiável, o `trust.run` é revogado** no broker:
  - na instalação nova;
  - numa atualização que alcança mais.

  Na primeira vez que ele rodar, a espera lista os comandos de novo. Sem broker
  para revogar, a instalação para.
- **`tessela catalog update`** aplica sozinho só as atualizações que não
  alcançam mais (uma linha mudou, um intervalo mudou). As outras ficam
  esperando um `install`, que mostra o que é novo. Um sidecar mudado aqui
  depois de instalado é deixado como está.
- **Um sidecar do catálogo é de terceiros.** Ele não escreve o nome nem o ícone
  de outro app que não o seu, e o id precisa casar com a chave de comparação.

### Os portais: o Tessela como backend

O `xdg-desktop-portal` é a porta que os Flatpaks usam para pedir permissões, e
ele delega a pergunta a um backend do ambiente de desktop
(`org.freedesktop.impl.portal.*`). Um processo `tessela portal`, sob demanda como
o bridge, serve:

- **`Access`:** o diálogo de permissão (câmera, microfone, apps em segundo
  plano), pelo prompt do Tessela;
- **`Settings`:** esquema de cor, cor de destaque e contraste, para que GTK, Qt e
  Electron sigam o tema do Tessela;
- **`Background`:** quais apps podem rodar sem janela;
- **`GlobalShortcuts`:** só onde o compositor deixa.

As decisões ficam no `xdg-permission-store`, que é do frontend dos portais, e não
no `permissions.db`. O Settings do Tessela as lê e as revoga pela interface
`PermissionStore`.

Qual backend serve cada portal sai do `portals.conf`. Como na 0029, o Tessela não
escreve a configuração do usuário: quem monta a sessão (a imagem do tessela-os, a
configuração do jaca) instala o `portals.conf` e o arquivo `.portal`. Um portal
que outro backend já serve fica com ele.

## O que isto não protege

- **O cgroup não é uma fronteira entre processos do mesmo usuário.** Um processo
  pode se mover para o escopo de outro app dentro da própria árvore delegada pelo
  systemd. Como na 0027, o broker sabe com quem está falando, mas um processo
  confiável pode se passar por outro. O que vem de `.flatpak-info` é sólido.
- **Um sidecar confiável roda comandos com a autoridade do usuário.** No Linux, o
  Landlock limita os comandos às pastas e à rede declaradas, mas o programa que
  ele chama pode falar com o D-Bus ou com um agente (o chaveiro, o `gpg-agent`) e
  fazer por ali o que quiser. A revisão do catálogo é a defesa principal.
- **Um índice velho e assinado continua valendo.** O índice não tem data de
  validade: quem controla o caminho até o catálogo pode servir uma versão
  antiga, assinada, e segurar um sidecar numa versão com defeito. Uma
  atualização nunca alcança mais sem o usuário ver.
- **A chave de um catálogo é do usuário que o acrescentou.** O Tessela confere
  a assinatura, não quem revisou.
- **Um app de fora sem Flatpak não é confinado.** O Tessela não monta um sandbox
  para apps gráficos: seria refazer o Flatpak (proxy de D-Bus, GPU, portais).

## Alternativas descartadas

- **Um formato de pacote novo, com o app dentro.** Competiria com Flatpak,
  AppImage e as distros, para onde o autor já publica, e obrigaria o Tessela a
  cuidar de dependências e atualizações.
- **Injetar código no app** (`LD_PRELOAD`, módulos de GTK ou de Qt). Quebra a
  cada versão do toolkit e anula os níveis de confiança.
- **Ler a janela pela acessibilidade (AT-SPI)** para montar widgets. Depende do
  layout da janela, que muda sem aviso.
- **D-Bus como protocolo entre o sidecar e o Tessela.** A 0029 já explica por
  que o D-Bus fica atrás dos providers.

## Fases

1. **Identidade.** `tessela open` num escopo; broker e bridge identificam por
   cgroup e por `.flatpak-info`. Feita: `tessela_dbus::origin`.
2. **Camada 1.** Ações, tipos e esquemas como intents; LauncherEntry; provedores
   de busca no farol. Feita:
   - o registro monta um app implícito por `.desktop` (fonte `desktop`), com um
     intent por ação, um `open-file` com os tipos e um `open-url` com os
     esquemas. Um app com `DBusActivatable` é lançado por
     `org.freedesktop.Application`;
   - `provider:badges` (`badges.read`) junta os sinais do LauncherEntry que o
     bridge escuta, e a barra do adwaita-shell mostra o contador nos ícones;
   - `provider:search` (`search.query`, `search.activate`) acha os provedores
     do GNOME e do KRunner, pergunta a todos ao mesmo tempo (1,5 s cada) e abre
     o resultado escolhido. O farol mostra uma seção por app.

   Ficou de fora, e vale saber:
   - um app chamar o intent implícito de outro (`intent:<app>/<nome>`): o
     registro só atende o farol e quem já tem `provider:registry`;
   - o farol não oferece `open-file` e `open-url` na busca digitada, só as
     ações;
   - um provedor de busca marcado `DefaultDisabled` fica desligado, e não há
     onde ligá-lo;
   - o LauncherEntry não se consulta, só se ouve: um contador posto antes do
     bridge subir só aparece no próximo sinal. E qualquer processo no barramento
     pode pôr contador no ícone de qualquer app. O bridge guarda quem mandou
     (`from`), e a entrada some quando esse processo sai do barramento;
   - o `LaunchSearch` (abrir o app na própria busca) só existe no GNOME.
3. **Sidecars.** `[native] desktop`, `flatpak` e `command`; os modelos; as fontes
   `badge`, `dbus`, `file` e `command`; `tessela wrap`. Provar com um app
   Electron, um app GTK em Flatpak, o `gh` e um script do xbar. Em andamento.
   Feito:
   - `[native]` aceita `desktop`, `flatpak` ou `command` (com `terminal`), um
     só deles ou `binary`. O `tessela open` roda o programa no escopo do app
     e não lhe entrega conexão com o broker: ele não saberia usá-la, e um
     Flatpak a levaria para dentro do sandbox. Sem `[surfaces]`, o
     `tessela run` manda usar o `tessela open`;
   - os modelos ficam em `packages/kit/sidecar/` e leem o
     `provider:source`, que um app confinado pode pedir. Um `command`, na
     carga ou num clique, exige app confiável, e a espera do `trust.run`
     lista os comandos. No Linux ele roda num Landlock próprio
     (`Ruleset::for_command`), com 30 s e 1 MiB de saída no máximo. Da saída
     do xbar só valem `href`, `color` e `refresh`: o que roda é o manifesto
     que diz;
   - um intent sem código: `open` é uma URL que os parâmetros preenchem,
     `run` um programa de que eles são argumentos inteiros (só app
     confiável). Os intents da camada 1 da entrada continuam na lista e
     rodam por `tessela open --action <nome> <sidecar>`, no escopo do
     sidecar;
   - `tessela wrap <id | programa | caminho>` escreve um sidecar mínimo em
     `~/.local/share/tessela/apps/<nome>/`, com os intents que a entrada
     oferece e exemplos comentados; `tessela unwrap` o tira. Não lê o
     AppStream e não põe ícone, porque o manifesto não tem campo de ícone: o
     ícone continua vindo do `.desktop`. Um AppImage entra pela entrada que
     o integrador dele criou, achada pelo executável;
   - `--shadow-desktop` escreve a cópia com `Exec=tessela open …` e a marca
     `X-Tessela-Sidecar=<nome>`, e recusa uma entrada que o usuário já
     escreveu ou que outro sidecar já copiou. O Tessela lê a entrada de
     baixo da cópia, e o `unwrap` só apaga a cópia com a marca do sidecar;
   - o registro publica `sidecars` (qual entrada tem qual sidecar) e atende
     `open`. O core do farol fala com ele pelo socket vizinho (o
     `provider:registry` da superfície) e lança essas entradas por `open`,
     inclusive pelos atalhos e apelidos; copiar e a prévia mostram
     `tessela open <sidecar>`. Sem o registro, a entrada abre como antes.
     Conferido em 2026-12-21 num contêiner Debian, com o `provider registry`
     e o core do farol na mesma pasta de serviços: a entrada com sidecar
     abriu pelo `open`, a outra direto, e com o registro parado a primeira
     abriu pela entrada.
   - as provas, em 2026-12-21 na VM `tessela-ll` (Fedora 44, kernel 7.3, sway
     sem tela), com o `tessela` sem GPUI e o widget pelo modo remoto:
     - um script no formato do xbar, como fonte `command`: leu o que `reads`
       dá e não `~/segredo`; só escreveu com `writes`; a rede só abriu com
       `net`. Para isso foi preciso corrigir o filtro seccomp, que recusava
       qualquer socket que não fosse Unix mesmo com `net`. Um item com
       `bash=` mostrou "não faz nada" e não rodou;
     - o `gh` 2.97: o `wrap` escreveu o sidecar, a espera do `trust.run`
       listou o comando do widget e o do intent, e o widget de PRs rodou
       confinado com `net` e mostrou o erro do `gh` sem token (saída 4);
     - a Calculadora do GNOME do Flathub: o `wrap` achou o Flatpak, o
       `tessela open` a abriu, e o registro ligou o sidecar à entrada que o
       Flatpak exporta e a abriu pelo `open`;
     - o VS Code 1.151 (RPM da Microsoft, Electron): abriu no Wayland, e
       `--action new-empty-window` abriu outra janela na mesma instância.
       Ver em Validação onde os processos dos dois foram parar.
   - o farol lista um sidecar de `command` com `terminal`, que não tem
     entrada: o registro o publica em `sidecars` como `{ app, command }`, e o
     farol mostra um item com o nome do sidecar e o ícone de terminal, que
     abre por `open` (ou por `tessela open`, sem o registro) e some quando o
     registro deixa de citá-lo. Um `command` sem `terminal` fica de fora:
     um programa de linha de comando lançado sem terminal não mostraria
     nada, como a entrada com `Terminal=true` não oferece intents. O sidecar
     dele serve aos widgets e intents. Conferido em 2026-12-21 no mesmo
     contêiner, com um `xdg-terminal-exec` falso.
4. **Catálogo.** Índice assinado, comparação local, a aba "Integrações". Feito,
   como descrito na camada 3:
   - `tessela catalog` (`apps/tessela/src/catalog.rs`): `add`, `remove`,
     `refresh`, `install`, `update` e `dismiss`. Sem argumento, lista os
     catálogos e o que sugerem;
   - o tópico `suggestions` do registro e a linha de sugestão no farol;
   - um catálogo de teste em `tools/catalog-test` (`gh`, `btop`, VS Code e
     Calculadora do GNOME) e um `build.py` que o assina.

   Conferido em 2026-12-21 num contêiner Debian, com o `provider registry` e o
   core do farol:
   - Busca e sugestão:
     - a chave errada foi recusada;
     - as quatro sugestões apareceram no registro e no farol ("calc" achou a
       da Calculadora);
     - o Enter abriu o terminal com a revisão;
     - o Ctrl+D tirou a do `btop`.
   - Atualizações:
     - a versão 2, que só mudou o intervalo, entrou pelo `update` e manteve o
       `trust.run`;
     - a 3, que lê `~/src`, esperou um `install`, que marcou o "new:" e
       revogou o `trust.run`;
     - um sidecar editado aqui ficou como estava.
   - Arquivos mexidos depois de assinar:
     - um manifesto trocado foi recusado;
     - com um índice trocado, o `refresh` falhou e o antigo continuou.

   Ficou de fora:
   - a aba "Integrações", que espera o Settings;
   - observar o `PATH`: um programa novo aparece na próxima varredura do
     registro;
   - **onde fica o catálogo oficial e quem o revisa** (Em aberto).
5. **Portais.** `Settings` e `Access` primeiro.
6. **SDKs** em JS/TS e C.

## Validação

O que precisa ser conferido numa sessão Linux de verdade (a VM Lima):

- ~~que o systemd de usuário aceita o escopo criado pelo `tessela open`~~:
  conferido em 2026-12-21 (Fedora 44, systemd de usuário numa sessão
  `limactl shell`). O escopo nasce em `app.slice`, o pid é o mesmo depois do
  `exec`, um filho com outro executável é reconhecido pelo escopo, e a unidade
  some quando o app sai. Com um Electron de verdade (o VS Code, na mesma VM),
  o Chromium cria ao subir o seu próprio `app-<id da entrada>-<pid>.scope`,
  sem lançador, e passa para lá o processo principal e o que ele inicia
  depois (os serviços do Node). Os zygotes, a GPU e o renderizador, que
  nasceram antes, ficam no `app-tessela-…`. Os dois nomes dão o mesmo app, e
  o bridge chama ambos de `desktop:com.microsoft.VSCode`. Mas o broker, que
  só aceita o escopo de lançador `tessela`, não reconheceria pelo escopo um
  auxiliar desses de um app Electron com `binary` próprio (0027): para ele
  vale o executável;
- ~~a leitura de `.flatpak-info` por `/proc/<pid>/root` sem privilégio~~:
  conferida com um sandbox do bubblewrap que monta o arquivo em `/`, como o
  Flatpak faz (o broker recusa o processo como app nativo, o bridge o chama de
  `flatpak:<id>`). Com um Flatpak de verdade (a Calculadora do GNOME), o
  `flatpak run` passa para o seu `app-flatpak-<id>-<aleatório>.scope`, e o
  escopo do Tessela fica vazio e some; o app, o bwrap e o `xdg-dbus-proxy`
  mostram `name=org.gnome.Calculator` no `.flatpak-info`;
- que o GNOME e o KDE nomeiam os escopos dos apps que lançam como esta ADR
  supõe, e a mesma coisa para o niri, que lança pelo próprio `spawn`;
- que o `xdg-desktop-portal` aceita um backend instalado em
  `~/.local/share/xdg-desktop-portal/portals/` ou se exige a pasta do sistema;
- quais apps de fato publicam o LauncherEntry fora do Unity e do KDE;
- ~~a camada 1 contra um barramento de verdade~~: conferida em 2026-12-21 na
  mesma VM. O provedor de busca da Calculadora do GNOME (ativado pelo D-Bus)
  respondeu `2+3*4`, um runner do KRunner falso em Python recebeu `Match` e
  `Run`, e um `.ini` de app não instalado foi ignorado. Contador, progresso e
  urgência de um emissor em Python chegaram ao `provider:badges` e sumiram
  quando ele saiu. Ações, `open-file` e `open-url` de um `.desktop` falso
  lançaram o programa com os argumentos certos. Falta um app `DBusActivatable`
  com ações, e apps reais (Nautilus, Telegram, Firefox).

## Consequências

- Um app instalado ganha lançador e intents sem que ninguém escreva nada, e
  widgets com um arquivo de poucas linhas, escrito por qualquer pessoa.
- O registro passa a ter três origens: apps Tessela, sidecars e apps implícitos.
  O devtools precisa dizer de onde veio cada um.
- O Tessela passa a manter um catálogo, com revisão e chave de assinatura. Sem
  ele, as camadas 1 e 2 continuam valendo.
- A 0027 continua: `[native] binary` é um sidecar escrito pelo próprio autor.

## Em aberto

- **Formato exato** dos modelos de widget e das fontes, e como um modelo mostra
  erro e vazio.
- **Onde fica o catálogo oficial**, quem revisa e quem guarda a chave. O
  formato e o código já não dependem disso.
- **Atualização de um sidecar** quando a saída de um comando muda de formato
  (`gh` com campos novos no `--json`).
- **macOS.** A camada 1 não tem equivalente direto (`Info.plist`, App Intents).
  Sidecars de terminal funcionariam igual.
