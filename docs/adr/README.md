# Decisões de arquitetura (ADRs)

Uma decisão por arquivo: contexto, decisão, consequências. Mudou de ideia?
Escreva um ADR novo que substitui o antigo; não reescreva o histórico.

| # | Decisão | Estado |
|---|---|---|
| [0001](0001-core-sem-io.md) | O core não faz I/O; tudo passa por módulos | aceita |
| [0002](0002-reatividade-no-host.md) | Reatividade mora no host, não no guest | aceita |
| [0003](0003-vocabulario-minimo-de-ui.md) | Vocabulário fechado, mínimo e voltado a UI | aceita |
| [0004](0004-capacidades.md) | Capacidades `tipo:recurso` declaradas no manifesto | aceita |
| [0005](0005-renderer-como-contrato.md) | Renderer é um trait; o modo remoto é previsto | aceita |
| [0006](0006-pontos-de-extensao-sob-demanda.md) | Pontos de extensão entram só com um app que precise | aceita |
| [0007](0007-features.md) | Toda peça opcional fica atrás de uma feature | aceita |
| [0008](0008-nome-provisorio.md) | Nome provisório "tessela"; licença MIT OR Apache-2.0 | aceita |
| [0009](0009-mensageria-interna.md) | Mensageria mira rede interna, não substituir email público | aceita |
| [0010](0010-vocabulario-com-schemas.md) | Nós genéricos validados por schema; componentes de app com fallback | aceita |
| [0011](0011-patches.md) | Frames são patches com ids estáveis | aceita |
| [0012](0012-acoes-declarativas.md) | Props de evento aceitam ações executadas pelo host | aceita |
| [0013](0013-pool-de-workers.md) | Pool de workers em vez de uma thread por extensão | aceita |
| [0014](0014-timers-persist-quotas.md) | Timers, `persist` e quotas por extensão | aceita |
| [0015](0015-projetos.md) | Projetos: entradas, pacotes `@nome`, superfícies, primitivos estilizados, temas | aceita |
| [0016](0016-dados-da-extensao.md) | Sinais de módulo pertencem à extensão; estado compartilhado e módulos de desktop | aceita |
| [0017](0017-memo-e-conteudo-oculto.md) | `memo()`; superfícies ocultas e popups fechados não são avaliados | aceita |
| [0018](0018-devtools.md) | Validar pelo devtools; modo `--nested` | aceita |
| [0019](0019-devtools-grafico.md) | Devtools gráfico; destacar e selecionar nós na shell | aceita |
| [0020](0020-paineis-e-controles-continuos.md) | Painéis sobre a barra; `Slider`, listas com altura máxima, texto que quebra | aceita |
| [0021](0021-movimento-no-renderer.md) | Movimento no renderer: `Slider` com `rate`/`at`, onda e `onCommit`; `Image` com `radius` e `fit` | aceita |
| [0022](0022-sdk-rust-e-servicos-num-processo.md) | SDK Rust; vários serviços num processo; o runner espera os sockets declarados | aceita |
| [0023](0023-arrastar-para-fora.md) | `Box drag`: arrastar arquivos para outras aplicações; a origem deixa o ponteiro passar | aceita |
| [0024](0024-ecossistema-broker-e-confinamento.md) | Ecossistema: níveis de confiança, broker, contribuições no manifesto e permissões em runtime | aceita |
| [0025](0025-edicao-no-input.md) | `Input` edita: cursor, seleção, área de transferência e composição pelo `InputHandler` | aceita |
| [0026](0026-componentes-ricos.md) | Componentes ricos: `TextArea`, `Markdown` e `Tree`, com fallback; só `Markdown` em widgets | aceita |
| [0027](0027-apps-externos.md) | Apps externos: `[native]` no manifesto, identidade pelas credenciais do par, `tessela open` e `tessela_service::platform` | aceita |
| [0028](0028-provider-secrets.md) | `provider:secrets`: o cofre do sistema com dono por app, sem texto claro; o índice no Settings; elevação pelo polkit e pelo Authorization Services | aceita |
| [0029](0029-integracao-com-o-sistema.md) | Integração com o sistema: um provider por função, um backend por SO; o Tessela em cima do D-Bus | aceita |
| [0030](0030-provider-calendar.md) | `provider:calendar`: CalDAV num cache SQLite, o tópico `events` sobre um intervalo, `create` e `update`; a senha no `provider:secrets`; o crate `tessela-caldav` | aceita |
| [0031](0031-backend-gnome.md) | Backend GNOME: uma extensão do Shell hospeda as superfícies da shell (cliente confiável pelo `Meta.WaylandClient`) e serve o backend GNOME de `provider:windows` | proposta |
| [0032](0032-luau-imports-blocos-e-tipos.md) | Luau: `require` de arquivos do projeto e de pacotes, `when`/`each`, blocos como filhos e `.d.luau` gerado dos schemas | aceita |
| [0033](0033-linguagem-compilada-para-js.md) | Uma linguagem estilo Kotlin, compilada no host para JS e executada pelo QuickJS: reatividade inferida, checagem pelos schemas, REPL | proposta |
| [0034](0034-gtk4-renderer-principal.md) | GTK 4 como renderer principal: paridade total com o GPUI antes de virar o padrão; layout em taffy, estilo como dados, modelos em `tessela-view` | aceita |
| [0035](0035-sidecars-e-catalogo.md) | Apps de fora: o que o desktop já publica (`.desktop`, portais, LauncherEntry), sidecars com modelos e fontes, identidade pelo escopo do systemd e um catálogo que sugere pelo que está instalado | proposta |
