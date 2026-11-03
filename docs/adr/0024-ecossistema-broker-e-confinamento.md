# 0024 — Ecossistema: níveis de confiança, broker, contribuições e permissões

Estado: aceita, implementada em parte. O corte vertical existe: intents, widgets como
superfícies remotas, broker (`tessela broker`), `permissions.db`, `settings.db`, o app
Settings e a cadeia de chamadas no devtools.
**O nível confinado confina só no Linux,** com Landlock e um filtro seccomp, e exige o
ABI 9 do Landlock: abaixo disso, ou sem Landlock, um app confinado não inicia (veja
[Confinamento](../ARCHITECTURE.md#confinamento)). No macOS, um app confinado roda sem
sandbox, e o log e o devtools dizem isso. Entre os processos fora de um sandbox, a
identidade ainda vem de `TESSELA_APP`, definido pelo runner. O manifesto ainda declara a
própria confiança: sem o campo o app é confinado, como decidido aqui, e um app que diz
`trusted` só roda depois que alguém aprova, uma vez, aquele app naquela pasta. O estado de cada parte está no [roteiro](../ARCHITECTURE.md#roteiro), fases 2a e 2b.

Complementa as ADRs [0004](0004-capacidades.md),
[0006](0006-pontos-de-extensao-sob-demanda.md) e
[0022](0022-sdk-rust-e-servicos-num-processo.md).

## Contexto
O tessela quer ser uma plataforma de ferramentas de desktop, primeiro no Linux:
não só uma biblioteca de interface, mas um ecossistema em que um app instalado
contribui com widgets, atalhos e ações para o resto do desktop, como os App
Intents no macOS. Um app típico deve caber em um ou dois arquivos TSX sobre
providers prontos. Apps de terceiros são objetivo de curto prazo, e eles podem
trazer o próprio provider em qualquer linguagem. Apps complexos (rede, jogos,
2D avançado) ficam fora do escopo.

O que existe hoje não sustenta isso:

- **O guest é isolado; o provider, não.** Um plugin é um processo comum, sem
  sandbox, iniciado por um comando do manifesto ([`plugins.rs`](../../apps/tessela/src/plugins.rs)).
  Instalar um app de terceiros equivaleria a executar um programa qualquer.
- **O próprio app concede suas capacidades.** `Grants` vem do manifesto e não
  muda depois de criado.
- **A capacidade vale pelo socket inteiro.** `service:farol` dá acesso a
  arquivos, histórico da área de transferência, encerramento de janelas e
  execução de programas. O protocolo não tem versão nem identifica quem chama
  ([`tessela-proto`](../../crates/tessela-proto/src/lib.rs)).
- **A identidade é trocável.** Vem do `tessela.toml`, e `--name` a substitui.
- **Um socket Unix só identifica o usuário**, e todos os apps rodam com o mesmo.
- **Bugs de memória do engine não são cobertos** ([ARCHITECTURE](../ARCHITECTURE.md)),
  e há um SIGSEGV em aberto no QuickJS quando um render passa do orçamento de
  CPU durante hot reload ([`NEEDS.md`](../../../adwaita-shell/NEEDS.md)).
- **Falta um lugar comum para o que é de sistema.** Farol e adwaita-shell
  duplicam apps, Hyprland e timers, porque um core externo não alcança os
  `Module` do runner. O kit mora na adwaita-shell, e o farol o importa por
  caminho relativo.

Um pop-up de permissão sobre esse modelo daria uma falsa sensação de segurança:
o socket controla quem fala com o provider, não o que o provider faz.

## Decisão

### Três níveis de confiança
| Nível | O que é | Contenção |
|---|---|---|
| **Sistema** | Broker, providers oficiais e Settings, entregues no pacote do tessela | Código revisado; cada provider cuida de um domínio |
| **Confiável** | Apps nativos instalados como tal (farol, adwaita-shell) | Nenhuma; a confiança total é declarada na instalação |
| **Confinado** | Apps de terceiros, o padrão | Sandbox do sistema, broker e permissões |

No nível confinado, o sandbox do sistema envolve o runner, o guest e os
providers do próprio app: bubblewrap ou Landlock no Linux. O provider recebe
só o próprio diretório de dados e um socket, sem home e sem rede. O runner
recebe também o necessário para desenhar (Wayland, GPU, fontes, ícones). Assim,
uma falha de memória no engine fica contida no app.

Parâmetros de sandbox são fixados ao iniciar o processo. Acesso à rede, portanto,
é declarado no manifesto, aprovado pelo usuário e só muda com um reinício.

Enquanto não houver mecanismo equivalente em outra plataforma, o nível confinado
não confina nela. Isto mudou o que se decidiu de início, que era deixá-lo indisponível:
um app confinado roda sem sandbox, para que o mesmo projeto rode no macOS, e diz isso no
log e em `tessela devtools overview`. No Linux, um kernel sem Landlock ou abaixo do ABI 9
recusa o app: ninguém lê um aviso no log, e confinado é o nível que ninguém escolheu.

### Um broker como centro
O desenho põe o Tessela no centro, e isso passa a ser um processo: um broker
pequeno, provisoriamente `tesselad`. Ele não renderiza apps, fica ocioso quando
nada acontece, e cada app continua com seu processo. O broker:

- inicia os processos confinados, e os providers sob demanda;
- mantém o registro de manifestos instalados;
- aplica as permissões, pede o consentimento e é o único a escrever nos bancos;
- roteia as chamadas e registra os traces.

**A identidade vem de quem iniciou o processo.** O broker abre o socket e passa
o descritor ao processo confinado. Quem está do outro lado é sabido, sem depender
do que o processo declara ou de caminhos no disco. Um processo confinado não vê
outros sockets.

O id do app é atribuído na instalação e fica ligado à chave do autor quando houver
pacotes assinados. Uma atualização assinada pela mesma chave mantém as permissões,
e capacidades novas pedem consentimento de novo, como previsto na ADR 0004. Uma
cópia de desenvolvimento (`farol dev`, `--name`) tem identidade própria e não
herda permissões.

Enquanto o id de instalação não existe, a identidade é o nome, ligado à pasta de
onde ele foi instalado. `tessela run` recusa um manifesto cujo nome pertence a um
app instalado em outra pasta: quem desenvolve uma cópia dele usa `--name`. `global`
não é nome de ninguém, `settings` só de um app do sistema, e as pastas do sistema
são lidas primeiro. Permissões e preferências continuam guardadas por nome: um app
desinstalado deixa as dele para quem tomar o nome depois.

Um app confinado pede só `context`, `state`, `timer`, `provider:files` e
`provider:settings`, e importa só do próprio projeto e dos pacotes. O resto é
recusado ao carregar, em superfícies e widgets. Curingas (`service:*`,
`provider:*`) e o provider de permissões são só de apps do sistema.

O protocolo ganha uma negociação de versão, e o broker carimba cada chamada com
`caller`. O nível confiável pode continuar falando direto com seus sockets: ele
tem esse poder de qualquer forma, e a ADR não finge o contrário.

### Providers
**Provider** é um processo que oferece dados de sistema (ler e assinar) e ações,
como relógio, arquivos e janelas. As fontes de busca do farol são outra coisa:
aqui se chamam **contribuições de busca**.

Cada provider declara **permissões nomeadas**, com um texto para o usuário, e
cada método ou tópico aponta para uma delas. O que não aponta para nenhuma fica
negado. A permissão pode ter escopo, como `files.read` em uma pasta.

```toml
[provider]
name = "notes"

[provider.permissions."notes.read"]
title = "Ler suas notas"
scoped = true
scope_arg = "notebook"   # de qual argumento vem o escopo; sem isto, `path`

[provider.permissions."notes.index"]
title = "Ver os nomes dos seus cadernos"

[provider.methods]
list = "notes.read"

[provider.topics]
notebooks = "notes.index"
```

Um provider oficial faz essa checagem em Rust e fica no binário. O de terceiros
não pode ser cobrado por isso, então quem aplica a tabela é o **gate**
(`apps/tessela/src/gate.rs`): um processo nosso que escuta no socket do provider,
enquanto o provider escuta em `gated/`, um diretório que o guest não sabe nomear.
Não mudam o provider nem o guest. Foi escolhido em vez de uma checagem no runner
porque o runner deve acabar dentro do sandbox do app, e a thread de UI nunca
espera por ele. Regras do gate:

- **Sem mapa, negado.** Método ou tópico fora da tabela volta como erro sem chegar
  ao provider. `[provider]` sem permissões nega tudo; um projeto sem `[provider]`
  (o farol) segue com o socket direto, sem gate, e vale só para o nível confiável.
- **O escopo sai do argumento declarado.** Precisa ser uma string não vazia; se não
  for, negado. O provider recebe a linha que o gate reescreveu, então uma chave
  repetida não é lida de um jeito lá e de outro aqui. A cobertura segue por
  componente de caminho (`a` cobre `a/b`); nomes e links simbólicos são dever do
  provider, porque só ele sabe o que o escopo significa. Tópicos não têm escopo.
- **A permissão é do provider.** A concessão fica sob (app, provider, permissão,
  escopo): `files.read` dado ao provider `files` não vale para outro que declare o
  mesmo nome. Um provider de terceiro não pode usar o nome de um oficial.
- **Toda chamada pergunta ao broker.** Nada fica guardado no gate, então revogar
  vale a partir da próxima chamada; uma assinatura cuja permissão caiu perde a
  conexão, e o runner, ao se reconectar, pergunta de novo.
- **A ordem vale por (permissão, escopo).** Um pedido esperando o usuário não
  segura os demais. Quem precisa ver um `add` num `list` de outra permissão espera
  a resposta do `add`, como em qualquer chamada assíncrona.

O título vem do manifesto, nunca do guest, e o pedido mostra também o app e o
provider. Caracteres de controle, invisíveis e de direção são recusados. Um título
que apenas soa como o sistema ("Atualização de segurança") não dá para detectar:
quem protege disso é o nome do app ao lado, e, um dia, a origem assinada do pacote.

O provider do próprio app roda num sandbox dele, e os dados dele saem do estado do
app, para `<state>/.data/<app>`: assim, o runner não alcança o que está atrás do gate.
Os providers oficiais e o gate ficam fora do sandbox do app, iniciados antes de ele
começar por um processo que não recebe comandos (`apps/tessela/src/outside.rs`).
`examples/notes` é o caminho inteiro, com o provider em Node.

O catálogo inicial vem do que já está duplicado: apps, Hyprland e timers. Depois,
serviços da adwaita-shell e do farol. Atrás deles fica o que varia por plataforma
ou compositor, como atalhos globais; no Linux, um provider oficial usa os portais
XDG quando houver um adequado.

`context` deixa de entregar relógio junto com usuário, hostname e home. Hora não
exige permissão; os dados pessoais, sim.

### Contribuições no manifesto
O manifesto declara o que o app oferece ao ecossistema, com esquemas. Assim, o
registro o conhece sem precisar executá-lo:

```toml
[[intents]]
name = "start-timer"
title = "Iniciar timer"
params = { minutes = "number" }

[[widgets]]
name = "next-timer"
entry = "src/widgets/next-timer.tsx"
refresh = "1m"

[[settings]]
title = "Timers"
schema = "settings.schema.toml"
```

O contrato é genérico e exposto por um provider de **registro**. A barra lateral,
o launcher e a tela de atalhos são consumidores comuns dele, e nenhum define um
contrato próprio. O protocolo externo do farol (`query`/`activate`) é o ponto de
partida das contribuições de busca.

**Um intent roda com a autoridade do app que o oferece, nunca com a de quem o
chama.** Os parâmetros são validados pelo esquema. O consumidor precisa da
permissão `intent:<app>/<nome>`, exceto em invocações iniciadas pelo usuário em
superfícies de sistema ou confiáveis. O trace guarda a cadeia de chamadas.

### Widgets são superfícies remotas
O código do widget roda no processo do app que o oferece, e a barra lateral só
desenha. O transporte reaproveita o `Patch` serializável e o
`Reconciler::snapshot` ([ADR 0011](0011-patches.md)) e os eventos que voltam,
como o modo remoto previsto na [ADR 0005](0005-renderer-como-contrato.md). Quem
desenha valida a árvore de novo, com um vocabulário restrito: sem popups, sem
`drag`, sem teclado exclusivo. Na primeira versão, imagens de widget são só
`icon:`, porque `asset:` e `file:` seriam resolvidos no processo de quem desenha,
não no do app.

O app não precisa ficar residente por causa de um widget: ele é avaliado sob
demanda, na cadência de `refresh`. Isso é necessário porque cada runner custa
dezenas de MiB (46 MB medidos no macOS, [`packaging/macos`](../../packaging/macos/README.md)).

### Permissões em runtime
- O manifesto **pede**; só vale o que o usuário aprovou.
- No primeiro uso, a chamada fica pendente e o broker mostra o pedido, com as
  opções permitir uma vez, permitir sempre e negar. Negar é um erro comum, que
  todo app tem de tratar.
- O erro diz de quem é o não, `denied/<causa>: <permissão>`: `kept` (decisão
  guardada), `person` (negado agora), `unanswered` (ninguém respondeu a tempo, e a
  próxima chamada pergunta de novo), `no-prompt` (não havia como perguntar),
  `broker` (quem decide não respondeu). A chamada é recusada em todas, mas só nas
  duas primeiras alguém disse não, e a janela não pode dizer que foi a pessoa nas
  outras. `@tessela/kit/lib/failure` traduz o erro numa frase para quem usa e deixa
  o erro original no log do app.
- O pedido é desenhado por uma superfície de sistema, que o guest não controla. Um
  app pode desenhar algo parecido na própria janela, mas clicar ali não concede
  nada: a decisão só vale quando passa pelo broker.
- **Para arquivos, o padrão é o seletor:** o usuário escolhe, e o app recebe acesso
  só ao que foi escolhido. Pedir uma pasta inteira é a exceção e deve soar como
  exceção.
- Tudo é revogável no Settings, e a revogação vale para as próximas chamadas e
  encerra as assinaturas ativas.

### Configurações
Dois arquivos SQLite separados, ambos escritos só pelo broker e invisíveis para
processos confinados: `permissions.db` e `settings.db`.

Três camadas, nesta ordem de precedência: padrão, sistema (inclui Nix), usuário.

Aparência e interação (tema, ícones, fontes, atalhos) são globais e aplicadas em
tempo real. Configurações de um app ficam no espaço dele, e ele só lê as suas e as
globais. Abas de terceiros no Settings começam por esquema, sem executar código
alheio dentro do Settings. Dados próprios de um app, como o SQLite do farol,
continuam com ele.

### Componentes
Não há plugin de GPUI carregado em runtime: Rust não tem ABI estável, e isso
exigiria a mesma versão do compilador e da GPUI, em processo e com acesso total.

- **Primitivas** (botão, texto, formulário) são o vocabulário, compiladas com o
  tessela, conforme as ADRs 0003 e 0010. Algo como mapas entra como primitiva
  oficial, ou mais tarde como superfície em outro processo.
- **Componentes TSX** são pacotes, e qualquer um pode publicar. O kit, o tema e
  a fonte de ícones saem da adwaita-shell para um pacote versionado do tessela.

### Compositor
O tessela não escreve um compositor, e nenhum app fala com um diretamente.

- **Requisito:** Wayland com `zwlr_layer_shell_v1`. Isso deixa o GNOME de fora para
  barras, launchers e painéis.
- **Referência: Hyprland.** É onde os apps já rodam, e o tessela, o farol e a
  adwaita-shell já têm integração com ele.
- **Contrato:** janelas, workspaces e atalhos globais ficam atrás de um provider
  oficial, e o que for específico do Hyprland fica no backend dele. Os dois módulos
  atuais (`tessela-desktop/src/hypr.rs` e `farol/core/src/platform/hyprland.rs`)
  viram esse backend. Protocolos padrão têm preferência sobre o IPC próprio do
  compositor quando cobrirem o caso.
- **Testes:** o sway continua no `--nested`. Ele já pegou um erro de protocolo que o
  Hyprland tolerava, e segue como segundo compositor em que a UI precisa funcionar.
- **Segundo backend de janelas:** entra quando alguém precisar, conforme a ADR 0006.
  O niri é o candidato natural.
- **Processos confinados** não recebem o socket de IPC do compositor. Só o provider
  oficial o usa.

### Debug
Toda chamada que passa pelo broker gera um trace com quem chamou, o provider, o
método, a decisão de permissão e o tempo, estendendo o `Probe`/`InvokeTrace`.
Conteúdo das chamadas só com opção explícita. O acesso aos traces é restrito às
ferramentas de debug, pela CLI ou pela UI, porque eles também expõem dados; um
processo confinado não os alcança.

## Validação
Dois apps de referência provam o modelo antes do catálogo crescer.

**Farol, no nível confiável:** prova que o contrato serve a um app real. Ele passa a
usar os providers oficiais de apps, janelas e arquivos no lugar do código próprio, e
a buscar intents no registro.

**Um gerenciador de arquivos, no nível confinado:** prova o que o farol não pode
provar, porque o core dele precisa de acesso amplo ao sistema. O app é feito em TSX
sobre o provider oficial de arquivos, mais um provider pequeno de miniaturas em Rust,
também confinado. Ele testa a promessa de "um ou dois arquivos TSX" e o caso mais
direto de permissão: pedir a home.

1. O manifesto declara um widget (pastas recentes) e um intent (abrir pasta).
2. A barra lateral mostra o widget, e o farol encontra e executa o intent.
3. Abrir a home dispara o pedido, e a decisão fica no SQLite.
4. O Settings revoga a permissão, e o acesso passa a falhar.
5. A ferramenta de debug mostra toda a cadeia.
6. Testes adversários: o provider de miniaturas tenta ler `~/.ssh`, abrir conexão de
   rede, abrir o socket de outro app ou do compositor e chamar um método sem
   permissão, e todas as tentativas falham.

**Bloqueia aceitar apps de terceiros de verdade:** o SIGSEGV do QuickJS investigado;
o que um cliente do Wayland confinado ainda pode pedir ao compositor (veja "Em aberto");
identidade atribuída pela instalação; `context` separado. Um projeto confinado pode
trazer só o plugin que é o seu `[provider]`, atrás do gate e em sandbox.

## Consequências
- O tessela ganha um processo residente, ao contrário de "um app, um processo e
  nada mais". É o preço de ter identidade e permissões confiáveis.
- O sandbox do sistema é uma parte central e depende do ambiente: há distros que
  restringem user namespaces, e X11 não isola apps entre si. O nível confinado
  exige Wayland.
- Os SDKs continuam simples, e o protocolo por socket continua valendo para
  qualquer linguagem. Um provider confinado não muda de código, só de ambiente.
- Farol e adwaita-shell seguem funcionando como confiáveis e migram aos poucos.
- Apps de terceiros passam a depender de uma política de compatibilidade para
  vocabulário, SDK e protocolo, porque não dá mais para corrigir tudo junto.
- O roteiro em `ARCHITECTURE.md` foi reescrito: permissões saíram da fase 4 e vieram
  junto com os providers.
- A regra da ADR 0006 continua: cada contribuição entra com um app que a usa. Por
  isso o corte vertical vem antes de qualquer outro tipo de contribuição.

## Em aberto
- **Runner confinado com GPU e Wayland:** funciona com Mesa e GPU Intel, em sway. Não
  foi testado com NVIDIA, cujos dispositivos têm regra, mas cuja biblioteca pode querer o
  que o domínio não dá, nem com Hyprland. Se o custo ou a compatibilidade não servirem,
  o guest volta a depender só do sandbox do engine, e o caminho para WASM, citado na
  arquitetura, ganha prioridade.
- **Kernels sem o ABI 9 do Landlock:** sem o direito de conectar por caminho, um runner
  tomado alcançaria o barramento da sessão, e por ele iniciaria o que quisesse fora do
  sandbox. Por isso o app confinado se recusa a iniciar, e boa parte das distribuições de
  hoje fica sem apps confinados. Para alcançá-las, faltaria receber os sockets já abertos,
  com um filtro que feche `connect`, ou usar outro meio (bubblewrap, um namespace de
  montagem).
- **Rede de um provider:** um provider confinado não tem rede nenhuma, e ainda não há
  como declará-la no manifesto.
- **Protocolos privilegiados do Wayland:** um runner confinado com acesso ao Wayland
  pode abrir layer-shell e cobrir a tela se o compositor não restringir. O caminho
  esperado é `wp_security_context_v1`, que marca o cliente como confinado e permite ao
  compositor limitar esses protocolos. Falta confirmar o suporte no Hyprland e o que
  ele restringe de fato; superfícies que um app confinado precise (como overlay)
  passariam a ser permissão.
- **Distribuição:** de onde vêm os pacotes, como são assinados e atualizados. A ADR
  só exige que a identidade venha da instalação.
- **Flatpak:** o BaseApp do branch `shared-runner` não combina de forma óbvia com um
  broker do lado do host e com sandbox aninhado. Pacotes nativos e Nix são a
  referência até isso ser estudado.
- **Pedidos com o app em segundo plano:** se aparecem, esperam ou falham.
- **Formato exato:** nomes de campo do manifesto, esquemas de intent e de
  configurações, e o transporte da superfície remota são ilustrativos aqui e serão
  definidos no corte vertical.
