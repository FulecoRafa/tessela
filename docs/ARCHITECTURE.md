# Arquitetura

> Nome provisório: **tessela** ([ADR 0008](adr/0008-nome-provisorio.md)).

Um framework para apps cuja interface e cujas extensões são escritas em
**Luau ou TSX**, rodam **em sandbox**, falam com o mundo só por **módulos**
declarados em manifesto e são desenhadas por **renderers trocáveis** (GPUI,
terminal, headless; depois remoto, HTML, LVGL...). Também serve para
extensões que não desenham nada.

## Camadas

```
extensões   Luau · TSX                         (código de usuário, sandboxed)
──────────────────────────────────────────────────────────────────────────
engines     tessela-luau · tessela-quickjs     trait EngineFactory / Engine
core        tessela-core                       grafo reativo, ownership, capacidades, quotas,
            tessela-view                       Instance; vocabulário, schemas, patches. SEM I/O.
host        tessela-host                       manifestos, pool de workers, hot reload,
                                               trait Renderer, renderer Headless
──────────────────────────────────────────────────────────────────────────
módulos     tessela-unix · tessela-timer       trait Module — o único caminho de I/O
            tessela-state · tessela-desktop
renderers   tessela-tui · tessela-gpui         trait Renderer (gpui: LayerBar e Shell)
fachada     tessela                            re-exporta tudo atrás de features
apps        apps/tessela                       runner de projetos e devtools, CLI e gráfico (`tessela`)
            apps/marathon                      a barra de exemplo do framework
```

Dependências só descem: engines, módulos e renderers dependem do core (e o
renderer do host), nunca uns dos outros. Trocar o GPUI por outro renderer, ou
rodar sem renderer nenhum, é não registrar aquela peça.

## O fluxo de uma extensão

```
widget.toml + entry ──▶ Instance (engine + grafo) ──▶ Vocabulary ──▶ Reconciler ──Frame(patches)──▶ Renderer
                            ▲          │ invoke       (valida, fallback)   (ids estáveis)            │
                            │ Inbound  ▼                                                             │ UiEvent
                            └──────  Module  ◀──────── ações declarativas ◀── função ou ação ────────┘
```

1. O host lê `widget.toml`, converte capacidades em `Grants` e limites em `Limits`.
2. A `Instance` escolhe o engine pela extensão do arquivo e roda os prelúdios:
   o do core (signals, `log`, `console`, componentes) e o de cada módulo registrado.
   Depois sela o sandbox.
3. O guest devolve uma árvore. Funções viram marcadores: `$bind` (prop
   reativa) ou `$fn` (handler); ações viram `$action`.
4. `render()` resolve os bindings sujos e valida a árvore contra o
   vocabulário (tipos de prop, obrigatórias, filhos).
5. O worker reescreve componentes que o renderer não desenha (fallback) e o
   `Reconciler` transforma a árvore em patches com ids estáveis.
6. Quando o guest chama um módulo (`use("power"):subscribe(...)`), o módulo
   checa a capacidade, cria recursos amarrados ao dono no grafo e responde
   depois por um `Sink` (`Inbound::Signal` ou `Inbound::Callback`).
7. Um evento do usuário volta como o valor da prop: função roda como handler;
   ação vai direto ao módulo, sem código da extensão.
8. Quando um binding re-executa ou a instância morre, o grafo descarta o que
   ela criou e chama `Module::release` para cada recurso.

## Contratos

| Trait | Onde | Responsabilidade |
|---|---|---|
| `EngineFactory` / `Engine` | core | carregar código, chamar funções, converter valores |
| `Module` | core | expor capacidades ao guest; único lugar com I/O |
| `Renderer` | host | aplicar patches, desenhar, devolver eventos; declarar o que desenha (`supports`) |
| extension point | — | só `kind = "view"` por enquanto ([ADR 0006](adr/0006-pontos-de-extensao-sob-demanda.md)) |

Serviços ficam fora do processo: qualquer programa que fale o protocolo de
`tessela-proto` num Unix socket (o módulo `tessela-unix` é o cliente). `sdk/`
tem helpers em Python, Go e Rust; o de Rust (`tessela-service`) serve vários
serviços num processo, um socket cada, que é como um projeto entrega seus
plugins num binário só, e o runner espera os sockets que um plugin declara
([ADR 0022](adr/0022-sdk-rust-e-servicos-num-processo.md)).

Escrever um módulo: implemente `Module` (nome, `invoke`, `release` e um
prelúdio por linguagem que usa os helpers privados `__rt.invoke`, `__rt.wrap`
e `__rt.define`). `tessela-unix` é o exemplo de referência.

## Features da fachada

| feature | traz | padrão |
|---|---|---|
| `luau` | engine Luau | ✓ |
| `quickjs` | engine JS/TSX | ✓ |
| `unix` | módulo de serviços por Unix socket | ✓ |
| `timer` | módulo de timers (`after`, `every`) | ✓ |
| `state` | `shared(key, initial, { store })` entre extensões ([ADR 0016](adr/0016-dados-da-extensao.md)) | |
| `desktop` | `ctx`, `hyprland`, `system`, `apps`, `tray` ([ADR 0016](adr/0016-dados-da-extensao.md)) | |
| `tui` | renderer de terminal | ✓ |
| `gpui` | renderer GPUI (layer-shell) | |

O renderer `Headless` está sempre disponível (testes e benchmarks).

`persist` guarda só na memória e vale enquanto o host vive, como a
[ADR 0014](adr/0014-timers-persist-quotas.md) decidiu. O que precisa sobreviver a um
reinício é `shared(key, initial, { store: true })`, da capacidade `state`.

## Garantias de sandbox

Testadas em `crates/tessela/tests/sandbox.rs`:

- sem autoridade ambiente nos dois engines (sem `io`, `require`, `fetch`, `import`...);
- capacidade não declarada é recusada pelo módulo; nomes de serviço não escapam do diretório;
- prelúdios imutáveis; helpers privados removidos antes do código do usuário;
- CPU por entrada, memória por instância, tamanho e profundidade da árvore;
- chamadas a módulos por segundo e recursos vivos por extensão;
- árvores validadas por schema; ações forjadas continuam sujeitas a capacidades;
- descartar a instância libera as assinaturas no serviço.

Não coberto: bugs de memória dentro do Luau ou do QuickJS (são C/C++). O
caminho para isso é rodar o engine em WASM, sem mudar a API do guest.

## Roteiro

| Fase | Entrega | App que valida |
|---|---|---|
| **0** ✓ | camadas, contratos, features, docs | marathon rodando sobre o framework |
| **1** ✓ | ids estáveis e patches, schemas e componentes de app com fallback, eventos de ponteiro, ações declarativas, timers, pool de workers, quotas, `persist` | marathon usando tudo isso, benchmark igual |
| **1.5** ✓ | projetos com entradas e pacotes, primitivos estilizados e temas, superfícies e popups, módulos de dados, `memo`, runner com plugins, devtools (CLI e gráfico, com destaque e seleção na shell) e `--nested` | adwaita-shell (barra, gaveta, launcher) |
| **2a** ✓ macOS e Linux | corte vertical da [ADR 0024](adr/0024-ecossistema-broker-e-confinamento.md): providers oficiais, intents, widgets como superfícies remotas, broker e permissões em runtime, configurações, app Settings, cadeia de chamadas no devtools | `examples/files`, `examples/sidebar`, `examples/settings` |
| **2b** em parte | confinamento: sandbox do sistema ✓ só no Linux, testes adversários ✓ (veja [Confinamento](#confinamento)); falta identidade dada pela instalação, broker no caminho das chamadas | `examples/files` confinado de fato, com um provider de miniaturas |
| **2c** | catálogo de providers (apps, janelas, timers), contribuições de busca, schemas → tipos, navegação por teclado | launcher completo; farol e adwaita-shell sobre os providers |
| **3** | modo remoto (patches + eventos pela rede), renderer HTML para celular | launchpad, controle de jogo |
| **4** | pacotes assinados, rede P2P; mensageria interna | "Malha", mensageria |

Permissões saíram da fase 4 e vieram com os providers, como a ADR 0024 pede. As fases
3 e 4 mantêm os números citados nas ADRs.

### O que a fase 2a entrega

- **Intents.** `[[intents]]` no manifesto, com parâmetros validados pelo esquema,
  `onIntent` e `intent()` no guest, e o provider `registry` para descobrir e
  executar. O intent roda no app que o oferece, iniciado se não estiver rodando, e
  as janelas dele sobem com foco.
  O launcher do farol (branch `shared-runner`) os encontra e executa.
- **Widgets.** `[[widgets]]` e `<Widget app name />`. O código roda em
  `tessela run <app> --widget <nome>`, e quem desenha valida a árvore de novo,
  com vocabulário restrito; dos componentes ricos, só o `Markdown` passa
  ([ADR 0026](adr/0026-componentes-ricos.md)).
- **Componentes ricos.** `TextArea`, `Markdown` e `Tree`
  ([ADR 0026](adr/0026-componentes-ricos.md)): o modelo fica em `tessela-view`
  (`edit.rs`, `markdown.rs`, `tree.rs`), o desenho no `tessela-gpui`, e os
  outros renderers mostram o fallback em `Text`. `examples/notes` e
  `examples/files` os usam.
- **Broker.** `tessela broker`, não `tesselad`: um por usuário, iniciado por quem
  pergunta primeiro. Uma chamada sem decisão fica pendente até o usuário escolher
  entre permitir uma vez, permitir sempre e negar; sem resposta em 120 s, é recusada
  sem guardar nada, e a próxima chamada pergunta de novo.
  A decisão fica em `permissions.db`. Só app confinado é perguntado; o que os
  outros fazem fica apenas no trace. Para mostrar um pedido, o broker inicia o
  Settings.
- **`files`.** Cada caminho passa por `files.read`, decidido pela pasta real. `pick`
  concede só o que foi escolhido no seletor do sistema.
- **Configurações.** `settings.db`, escrito só pelo broker, em três camadas (padrão
  do esquema, sistema, usuário). Esquemas são dados, as mudanças chegam em tempo
  real, e o provider `settings` dá a cada app o próprio espaço e o global.
- **Settings.** Desenha os pedidos de permissão, as abas vindas dos esquemas, as
  permissões revogáveis e a atividade recente. Está em `examples/settings`, e nenhum
  pacote o entrega ainda: precisa de `$TESSELA_SYSTEM_APPS` ou `share/tessela/apps`.
- **Debug.** O broker guarda as últimas 2000 decisões, sem o conteúdo das chamadas.
  Num app rodando com `--devtools`, `tessela devtools chain` junta cada uma à chamada
  que a causou: superfície, provider e método, decisão, espera pelo usuário, resultado
  e tempo total. Também mostra intents saindo e chegando. O processo de um widget não
  tem devtools a menos que `TESSELA_DEVTOOLS=1`.
- **Apps que ninguém abriu à mão.** O que é aberto por um intent, o Settings aberto pelo
  broker e o processo de um widget escrevem o stderr em `stderr.log`, no diretório de
  runtime do app (`$XDG_RUNTIME_DIR/tessela/<app>/`, ou `<app>.widget-<nome>/`). O arquivo
  recomeça a cada partida e fica em torno de 1 MiB. Um widget sob uma shell aberta num
  terminal escreve no terminal. `TESSELA_DEVTOOLS=1` no ambiente vale por `--devtools`,
  `TESSELA_HEADLESS=1` por `--headless`, e os dois são herdados pelo que o runner abre:
  `tessela devtools --project files` alcança um app aberto por um intent, e
  `--project files.widget-recent` um widget. Quem é aberto pelo broker herda o ambiente
  do broker, não o de quem pediu.
- **Uma execução por app.** Os sockets são achados pelo nome, então a segunda execução
  tomaria os da primeira. `instance.lock` fica preso enquanto ela vive, e quem chega
  depois pede à primeira que abra o intent `open`, se houver, ou diz quem está rodando.
  `--name` dá outra identidade. Widgets ficam de fora: cada shell que mostra um inicia o
  seu.
- **Providers de terceiros.** `[provider]` no manifesto declara métodos, tópicos e
  permissões, com título e, se for o caso, o argumento que dá o escopo. O provider não
  decide nada e nunca fala com o broker: o guest chama `services/<nome>.sock`, onde está
  o gate (`gate.rs`), e o provider fica em `gated/`. O que não está no manifesto é negado
  ali, e cada chamada do resto vai ao broker. `examples/notes` é um, em Node.
- **O Settings é por tela.** Um pedido de permissão precisa aparecer onde o usuário está,
  então o broker mantém um Settings por `WAYLAND_DISPLAY` ou `DISPLAY` de quem perguntou,
  chamado `settings-wayland-2` e afins. Todos mostram os mesmos pedidos, e a primeira
  resposta decide.
- **Linux.** O Wayland é o caminho principal, com `zwlr_layer_shell_v1` e o Hyprland como
  referência. O seletor de pasta usa o portal, depois `zenity`. Sem `WAYLAND_DISPLAY` nem
  `DISPLAY`, o runner recusa partir, a menos que seja `--headless` ou `--nested`.

### Confinamento

No Linux, `trust = "confined"` é Landlock mais um filtro seccomp
(`apps/tessela/src/confine.rs`), contra o engine ou a GPU tomados por código nativo.
O que vale em cada execução sai em uma linha no início do log e em
`tessela devtools overview`. `tessela run <app> --confine-check` tenta tudo de dentro
do sandbox e mostra o errno de cada tentativa; `apps/tessela/tests/confine.rs` faz o
mesmo num mundo só dele.

- **Um processo fica de fora.** O domínio passa para tudo que o processo inicia, e
  providers existem para fazer o que o runner não pode. Então o runner se divide antes
  de entrar, ainda com uma só thread. A metade de fora (`outside.rs`) inicia os
  providers e o gate com o que o manifesto dizia antes do fork, e não aceita
  pedido para iniciar nada. Só ouve um tipo de pedido pelo par de sockets: um intent
  do próprio app, conferido com o manifesto. Ela morre junto com o runner.
- **O runner** lê o sistema (`/usr`, `/lib*`, `/bin`, `/opt`, `/etc`, `/sys`, a store
  do Nix ou do Guix), o projeto, as fontes e os ícones. Escreve só em
  `<state>/<app>`, abre a GPU e conecta, por caminho, só ao compositor e a `services/`.
  Não executa nada, não tem TCP nem UDP, não sinaliza nem inspeciona outro processo, e
  de `/proc` lê só uma lista de entradas.
- **O provider do próprio app** roda atrás do gate, num domínio dele: executa o sistema
  e o projeto, escreve só em `<state>/.data/<app>` e cria seu socket em `gated/`. De
  `/proc` lê a mesma lista do runner, com `loadavg`, `uptime` e `version` a mais, que o
  Node pede. Não tem rede nenhuma, como a ADR pede: ainda não há como declarar rede.
- **Providers oficiais, gate e broker ficam de fora.** Quem é o app sai do ambiente que
  a metade de fora deu ao provider, nunca do guest. Apps `trusted` e `system` rodam
  como sempre.
- **O broker** não sobe de dentro de um sandbox: `broker::connect` recusa, e quem o
  inicia é a metade de fora. Todo pedido a ele carrega um token de um arquivo 0600 que
  nenhuma regra cobre, então um processo confinado não pode se dizer `settings` nem
  mandar `decide`, nem nos kernels em que alcança o socket.
- **O portal** é alcançado de fora: o esquema de cores chega ao runner pela metade de
  fora, e o seletor de pasta roda no provider `files`.
- **O que depende do kernel:** no Linux, sem Landlock ou abaixo do ABI 9, um app
  confinado não inicia, e o erro diz o que falta. Não há opção para contornar: resta um
  kernel mais novo ou um app `trusted`, com alguém aprovando. Fora do Linux o app roda
  como antes, e o log e o overview dizem `NOT confined`.
- **Dizer `trusted` não basta.** Nada de um app assim roda, nem os plugins, até alguém
  concordar uma vez para aquele app naquela pasta. É uma pergunta comum ao broker,
  `tessela/trust.run`, que aparece nas Configurações e se revoga como as outras. Sem
  tela, `tessela permissions approve DIR` diz sim. Qualquer falha é recusa. "Permitir uma
  vez" deixa a execução subir e não salva nada, então ela ainda ouve as outras perguntas
  como um app confinado. `system` não pergunta: só o que vem com o Tessela pode dizer isso.

### O que ainda não é verdade

- **Só o Linux com Landlock ABI 9 confina contra código nativo, e nele um app confinado
  depende disso para rodar.** Boa parte das distribuições de hoje tem kernel mais velho, e
  ali apps confinados não iniciam. No macOS nada é imposto, embora o app rode.
- **O Wayland não isola os apps.** O socket do compositor é todo o protocolo: nada usa
  `wp_security_context_v1`, então um runner tomado pode pedir layer-shell, captura de
  tela, teclado virtual ou a área de transferência, se o compositor os oferecer.
- **O que o Landlock não vê continua aberto.** `stat`, `access`, `readlink` e a
  caminhada por caminhos mostram nomes e tamanhos do home. `/etc` e `/sys` são legíveis,
  e um dotfile que é link para a store (home-manager) também. `setpriority` e `prlimit`
  alcançam outros processos do usuário. O filtro só existe em x86_64 e aarch64.
- **O que um provider de terceiro inicia tem menos `/proc` que ele.** As regras entram
  entre o fork e o exec, com o pid do provider. Um filho é outro pid. O Node roda inteiro
  iniciado direto, ou por um wrapper que faz `exec`. Sob um wrapper que não faz, ele sobe e
  serve, mas `process.memoryUsage()` falha com `EACCES`.
- **`--confine-check` tenta de verdade.** Para provar que não alcança, ele conecta nos
  sockets reais da sessão, inclusive no do compositor: as tentativas são recusadas e nada
  é enviado.
- **A identidade é declarada entre os que estão fora do sandbox.** Vem de `TESSELA_APP`,
  definido pelo runner e trocável com `--name`. Qualquer processo do mesmo usuário fora
  de um sandbox lê o token e alcança os sockets (broker, providers, `intents.sock`), e
  pode reescrever `permissions.db`. O broker decide para apps que cooperam.
- **A aprovação de `trusted` vale para a pasta, não para o conteúdo.** Quem troca o que
  há numa pasta já aprovada continua aprovado. Só `system` depende de onde o app está.
- **O broker só responde.** Ele não inicia processos confinados (só o Settings) nem
  roteia chamadas: quem pergunta antes de agir é o provider oficial, ou o gate diante de
  um provider de terceiro. O protocolo não tem versão nem `caller`.
- **O catálogo de providers é pequeno.** Os oficiais são `files`, `permissions`,
  `registry`, `settings`, `secrets` e `calendar`. O `secrets` não foi usado contra o
  chaveiro real, e o `calendar` não foi usado contra um servidor CalDAV real. O `command` de um provider de terceiro só tem
  limites no Linux, no domínio dele; no macOS roda como o usuário.
- **Intents não têm permissão.** `intent:<app>/<nome>` não existe, por isso um app
  confinado não pode usar `provider:registry`. Entregar um intent não passa pelo
  broker, e o app de destino não sabe quem chamou.
- **Widgets não são sob demanda.** O processo vive enquanto o widget é mostrado, um
  runner por widget. O `refresh` da ADR não existe no manifesto, que recusa o campo.
- **O log de stderr de um app pode passar um pouco de 1 MiB.** O corte é uma conferência
  a cada 2 s, então passa do limite o que o app escrever nesse intervalo. Um widget só
  zera o log quando o host que sobe é o primeiro; outro host dele continua escrevendo no
  mesmo arquivo.
- **Revogar não alcança tudo o que já foi entregue.** Vale da próxima chamada em diante.
  Diante do gate, a assinatura perdida tem a conexão fechada, o runner assina de novo e a
  pergunta volta. Por isso **Esquecer pergunta outra vez logo em seguida** quando o app
  está assinando: esquecer é voltar a não ter decisão, não negar. Quem quer parar nega.
- **`context` não foi separado:** relógio continua junto com usuário, hostname e home.
- **Uma execução à mão deixa o broker rodando.** O broker sobe quando alguém pergunta e
  não sai quando quem perguntou sai. Só termina quando o socket dele some, como ao fim
  da sessão.
- **O `Input` e o `TextArea` editam, mas têm lacunas** ([ADR 0025](adr/0025-edicao-no-input.md),
  [ADR 0026](adr/0026-componentes-ricos.md)). Não há seleção primária nem colar com o botão
  do meio. Um guest que recusa uma tecla deixando o valor como estava só é ouvido quando o
  foco sai do campo.
- **`Markdown` e `Tree` são o começo.** O `Markdown` não seleciona nem copia texto e não
  mostra imagens; a `Tree` não tem seleção múltipla nem arrastar, e as linhas dela não
  são nós do devtools. Os três componentes ricos só foram experimentados no Mac: no Linux,
  composição no Wayland, fontes e rolagem ainda não foram vistas.
- **Trazer uma janela para a frente depende do compositor.** O Tessela pede com
  xdg-activation. No Hyprland, com `misc:focus_on_activate` no padrão (`false`), a janela
  só fica marcada como urgente: um intent para um app em outro workspace não mostra nada.
  Com a opção ligada, o Hyprland muda para o workspace dela e dá o foco. A opção é da
  sessão inteira e deixa qualquer programa pedir o foco, então é de quem usa: o
  [README](../README.md#rodando-um-projeto) a recomenda, e o Tessela não a muda nem fala com o
  Hyprland para contornar.
- **O confinamento foi verificado numa máquina só:** NixOS, kernel 7.1.5, Landlock ABI 9,
  GPU Intel com Mesa, em sway sem tela e no Hyprland 0.56 de uma sessão real, onde files e
  notes rodaram confinados com ponteiro e teclado reais, e o portal foi usado até o fim.
  Não foram verificados o `zenity`, X11, NVIDIA, outra distro e um kernel de verdade abaixo
  do ABI 9. Também falta conferir no Hyprland que o que `tessela-desktop` lê do socket
  dele fica vazio num app confinado.
- **Validação da ADR 0024:** faltam o provider de miniaturas e a migração do farol para
  os providers de apps, janelas e arquivos. Os testes adversários usam um provider em
  shell, no lugar do de miniaturas. O SIGSEGV do QuickJS segue em aberto, e nenhum teste
  o reproduz.

Decisões registradas em [`docs/adr/`](adr/).
