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
   o do core (signals, `log`, componentes) e o de cada módulo registrado.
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
| **2a** ✓ só no macOS | corte vertical da [ADR 0024](adr/0024-ecossistema-broker-e-confinamento.md): providers oficiais, intents, widgets como superfícies remotas, broker e permissões em runtime, configurações, app Settings, cadeia de chamadas no devtools | `examples/files`, `examples/sidebar`, `examples/settings` |
| **2b** | confinamento: sandbox do sistema, identidade dada pela instalação, broker no caminho das chamadas, permissões de providers de terceiros, testes adversários | `examples/files` confinado de fato, com um provider de miniaturas |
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
  com vocabulário restrito.
- **Broker.** `tessela broker`, não `tesselad`: um por usuário, iniciado por quem
  pergunta primeiro. Uma chamada sem decisão fica pendente até o usuário escolher
  entre permitir uma vez, permitir sempre e negar; sem resposta em 120 s, é negada.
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
  terminal escreve no terminal. `TESSELA_DEVTOOLS=1` no ambiente vale por `--devtools`
  e é herdado pelo que o runner abre: `tessela devtools --project files` alcança um app
  aberto por um intent, e `--project files.widget-recent` um widget. Quem é aberto pelo
  broker herda o ambiente do broker, não o de quem pediu.

### O que ainda não é verdade

- **O nível confinado não confina.** Não há bubblewrap nem Landlock em lugar nenhum.
  `trust = "confined"` só faz o runner recusar `plugins` e `provider:registry` e
  avisar no log; o processo roda como qualquer outro.
- **A identidade é declarada.** Vem de `TESSELA_APP`, definido pelo runner e trocável
  com `--name`. Até haver confinamento, os sockets (broker, providers, `intents.sock`)
  estão ao alcance de qualquer processo do mesmo usuário. O broker decide para apps
  que cooperam.
- **O manifesto declara a própria confiança.** Só `system` depende de onde o app está.
  `trusted` vale para quem escrever `trusted`, e sem o campo o padrão no código é
  `Trusted`, enquanto a ADR diz Confinado.
- **O broker só responde.** Ele não inicia processos confinados (só o Settings) nem
  roteia chamadas: é o provider quem pergunta antes de agir, e hoje só `files` pergunta.
  O protocolo não tem versão nem `caller`.
- **Providers de terceiros não têm permissões.** `[provider.permissions]` não existe, e
  os oficiais são só quatro: `files`, `permissions`, `registry` e `settings`.
- **Intents não têm permissão.** `intent:<app>/<nome>` não existe, por isso um app
  confinado não pode usar `provider:registry`. Entregar um intent não passa pelo
  broker, e o app de destino não sabe quem chamou.
- **Widgets não são sob demanda.** O processo vive enquanto o widget é mostrado, um
  runner por widget. O `refresh` da ADR não existe no manifesto, que recusa o campo.
- **Revogar vale só para as próximas chamadas.** Assinaturas ativas não são encerradas.
- **`context` não foi separado:** relógio continua junto com usuário, hostname e home.
- **Nada disto foi verificado no Linux ou no Wayland.** O corte rodou no macOS, sem
  layer-shell nem Hyprland.
- **Validação da ADR 0024:** faltam o provider de miniaturas, os testes adversários e a
  migração do farol para os providers de apps, janelas e arquivos. O SIGSEGV do QuickJS
  segue em aberto, e nenhum teste o reproduz.

Decisões registradas em [`docs/adr/`](adr/).
