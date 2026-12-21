# Devtools no GTK (frente F do ADR 0034)

Dezembro de 2026. O ADR 0034 torna o GTK 4 o renderer principal. A frente F
cobre os dois lados do devtools (ADR 0019):

- **o lado do renderer:** contorno, modo de seleção e as sondas
  (`RenderProbe`);
- **a janela gráfica:** o `devtools_ui`, escrito em GPUI cru, que precisa rodar
  sem GPUI.

## Decisão: a janela é gtk4-rs, não um app do vocabulário

O devtools gráfico novo (`apps/tessela/src/devtools_gtk/`) é escrito
direto em gtk4-rs. Não é um projeto Tessela (`.tsx`/`.tes`). Os motivos:

1. **A ferramenta não pode depender do que ela diagnostica.** Um app do
   vocabulário rodaria no mesmo host, nos mesmos patches e no mesmo renderer
   GTK que está sendo portado. Se uma frente (B a E) quebrar um tipo, o
   devtools quebra junto, justo quando é necessário. Hoje vários tipos ainda
   são rebaixados (Tree → Column, TextArea → Text, Popup → Spacer). O painel
   Elements precisa de uma árvore, e o `Tree` do vocabulário ainda não existe
   no GTK.
2. **Ele também se veria.** Um app do vocabulário é um projeto com host
   próprio e entra no registro de projetos. Assim, o devtools teria um
   devtools, a lista de projetos o mostraria e o `tessela devtools` sem
   argumento poderia escolher ele mesmo.
3. **O volume não cabe no vocabulário.** O console e o desempenho guardam
   até 5000 registros por lista, e a árvore tem milhares de nós. O
   `gtk::ListView` só cria as linhas visíveis. No vocabulário, cada linha
   seria um nó com patches em JSON indo e voltando pelo host, e o vocabulário
   não tem lista virtualizada. O gráfico de frames também precisa de um
   desenho livre (`DrawingArea` com cairo), que o vocabulário não oferece.
4. **O GTK dá de graça o que o GPUI cru obrigava a escrever à mão:**
   - campos de texto com IME (`SearchEntry`, `Entry`);
   - divisória arrastável (`Paned`);
   - links em texto (`<a>` no Pango markup);
   - rolagem e acessibilidade (AT-SPI).

   Por isso o lado GTK tem ≈2100 linhas, contra ≈5300 do `devtools_ui`.

O custo é manter duas janelas enquanto o GPUI existir. Para isso, a lógica
que não depende de toolkit foi tirada das duas e posta num só lugar:

- `devtools_model.rs`: as linhas da árvore, a busca que abre o caminho até
  os achados, os níveis do console, a descrição dos limites e os canais;
- `devtools_link.rs`: a conexão com o projeto, sem saber de toolkit.

O `devtools_link.rs` entrega `Msg` por um `Out` (um closure). O GPUI usa um
mpsc do futures, e o GTK usa um `async_channel` lido no laço do glib. Quando
o GPUI sair, apaga-se o `devtools_ui/`.

## Como escolher

A regra continua uma só, a de `gtk_wanted()` em `apps/tessela/src/lib.rs`:

- um build só com a feature `gtk` usa o GTK;
- um build com `gpui` e `gtk` usa o GPUI, a não ser com
  `TESSELA_RENDERER=gtk`.

`tessela run` e `tessela devtools` (a janela) seguem a mesma regra. Um build
sem nenhuma das duas features responde com um erro ao `tessela devtools`.

## O lado do renderer

Os tipos compartilhados saíram do `tessela-gpui` e foram para
`tessela_host::inspect`: `WindowInfo`, `InspectCommand`, `InspectControl`,
`RenderProbe` e `Inspector`. O `tessela-gpui` os reexporta, então os caminhos
antigos continuam valendo.

O `InspectControl` agora embrulha um closure, e não mais um canal do
`futures`. Assim, cada renderer usa o canal do seu laço de eventos.

`crates/tessela-gtk/src/inspect.rs` faz o mesmo que o `inspect_layer` do
GPUI. Como o GTK mantém os widgets, ele não desenha nada por cima da janela:

| o quê | como, no GTK |
|---|---|
| Contorno (`Highlight`) | O widget do nó ganha a classe `tessela-inspect`, de uma folha em USER+1 (acima da gerada). Essa folha pinta um fundo translúcido e um `outline` azul. |
| Etiqueta `Tipo #id l×a` | Um `gtk::Popover` sem seta e sem foco, preso à janela e apontando para o alvo. |
| Seleção (`Pick`) | Um `EventControllerLegacy` em fase de captura em cada janela. Ele consome movimento, clique e rolagem antes dos widgets, então nenhum handler dispara. O nó sob o ponteiro vem de `window.pick`, subindo até o widget de algum nó. Um `EventControllerMotion` também lê o `enter`, porque o controlador legado não recebe cruzamentos: um ponteiro que pousa na janela sem se mover (um warp, uma janela mapeada embaixo dele) já mostra a etiqueta. O clique esquerdo escolhe e o direito cancela. O cursor vira `crosshair`. |
| `measured` | `compute_bounds` relativo ao conteúdo da janela. É conferido a cada frame pintado (`after_paint` do frame clock) e só é enviado quando muda. |
| `rendered` / `drawn` | Do frame de patches chegar até a janela ser pintada, e o tamanho com que ela foi pintada. |
| `windows` | Um `WindowInfo` por janela, lido das props. No Linux, as âncoras, margens, camada e teclado vêm do gtk4-layer-shell. |

Mudanças nos arquivos do renderer, ambas aditivas:

- `lib.rs`: `mod inspect` e o campo `Shell::inspector`;
- `ui.rs`: o campo `inspect`, `inspect::start` em `run` e `inspect_before`/
  `inspect_after` em volta de cada `apply`.

Os arquivos de tipos e o `surfaces.rs` (frente E) não foram tocados.

## A janela: o que foi portado

| painel | GPUI (`devtools_ui`) | GTK (`devtools_gtk`) |
|---|---|---|
| Barra de cima | abas, status (clicar some), ponto de conexão, projeto | igual |
| **Elements** | árvore com expandir e recolher, busca (Enter vai ao próximo achado), seleção, hover que contorna, botão de seleção, abas por superfície (mostra "hidden"), painel do nó (título, caminho clicável, handlers com "▶ Invoke" e payload JSON, props, limites desenhados, filhos) | igual |
| **Console** | limpar, filtro de texto, níveis com contagem, fonte (todas, host ou uma superfície), cauda seguida, marcas ✖▲ℹ·, `at` | igual |
| **Performance** | pausar e limpar, cartões por superfície, gráfico dos últimos 180 frames (escala no p90, linha de 16,7 ms, barras sem patch esmaecidas, topo vermelho fora da escala), detalhe do frame (mudanças +/-) ou lista das renders recentes | igual; clicar na barra seleciona o frame |
| **Network** | limpar, filtro de texto, tipos (call, signal, callback, finished, event), contagem e tamanho, colunas com barra de duração (amarela acima de 16 ms), clicar seleciona e mostra o detalhe ao lado (geral, argumentos e resultado, payload ou detalhe) | igual |
| **Application** | navegação Shared state, Desktop topics, Windows, Plugins; editar um valor compartilhado (JSON, Enter aplica, chave nova), tópicos só leitura, janelas com camada, âncoras, tamanho, margem, flags e "◉ Capture" (mostra a captura), plugins com pid e reinícios | igual |

### Como a janela GTK é feita

- O estado fica num `RefCell<State>`. Cada mudança marca bits de sujeira
  (TOP, TREE, NODE, CONSOLE, PERF, NET, APP), e um `idle` redesenha só as partes sujas
  da aba visível.
- Os handlers de sinal passam por `with(&Weak<Dt>, f)`. Se o estado estiver
  emprestado (o GTK emite eventos de cruzamento quando um filho é
  desparentado no meio do redesenho), a mudança é adiada para um
  `idle_add_local_once`, em vez de entrar em pânico com `BorrowMutError`.
- As listas (árvore, console e rede) são `ListView` sobre um `StringList` de ids.
  `sync_ids` aplica a diferença: tira do começo os registros que caíram e
  emenda no meio entre prefixo e sufixo comuns. Assim a rolagem se mantém e
  só as linhas visíveis são religadas.
- O campo de payload do Invoke é um só `Entry` persistente, para não perder o
  foco quando a árvore se atualiza. O mesmo vale para os dois campos do
  editor de valores compartilhados, já que o estado chega a cada segundo.

## O que falta

- **Seleção:**
  - os eventos de cruzamento ainda chegam aos widgets, então um hover pode
    aparecer durante a seleção;
  - o popover de um menu não é selecionável;
  - janelas de popup não são relatadas (`popup: None`), porque o `Popup` do
    vocabulário ainda é rebaixado no GTK (frente E);
  - o cursor de um filho (texto, por exemplo) pode cobrir o `crosshair`.
- **Etiqueta:** pode ficar fora da janela, já que é um popover. No GPUI ela
  fica presa dentro.
- **Shell GTK:** ainda não tem imagens nem `raise`. Isso é das frentes C e E,
  não do devtools.

## Verificação

Conferido em 2026-12-21 no harness do sway em Docker (container `tgtk-f`,
da mesma imagem do `tgtk`, com o volume `tessela-target`). O app foi o
`gtkspike` como app de sistema, rodando
`TESSELA_RENDERER=gtk tessela run … --devtools`, e o ponteiro foi o `vptr`
do branch do harness de paridade (que tem `click right`).

| o quê | resultado |
|---|---|
| `devtools highlight window 7` | contorno e etiqueta `Box #7 92×34` no lugar certo; `node window 7` passa a dar `bounds [20, 634, 92, 34]`, relativo à janela, o que bate com a tela |
| `devtools pick` e clique com o `vptr` | escolhe `window #8 Label`, `bar #4 Button` e `parity #128 Label`, nas três superfícies; o clique é consumido (os contadores ficam em 0) |
| hover durante a seleção | a etiqueta segue o ponteiro. Antes do `enter` ser lido, um warp direto para dentro da janela não mostrava nada até o primeiro movimento; corrigido e conferido de novo |
| clique direito | cancela (`cancelled`, registro com `id: null`) |
| janela `tessela devtools ui` no GTK | abre (app id `tessela-devtools`), sem avisos nem panics no log |
| Elements | árvore, seleção de linha (contorna o nó no shell), abas por superfície, painel do nó com caminho, props e limites; o botão **Pick** da janela escolhe o `Spacer` da barra e troca a árvore para a barra |
| Console | registros com selo da origem, chips de nível com contagem, chips de origem; digitar no filtro filtra |
| Performance | cartões por superfície, gráfico com a linha de 16,7 ms, renders recentes com os patches (`#4 Button label="cliques 4"`); clicar numa barra mostra as mudanças do frame |
| clippy no Linux | `tessela-gtk`, `tessela-cli --features gtk` e `--no-default-features --features gtk` sem avisos no código novo |
| testes no Mac | `cargo test -p tessela-cli --features gtk`: todos passam |

Não conferido: rodar o binário feito com `--no-default-features --features
gtk` (sem GPUI nenhum). Ele só passou pelo clippy. O build sobrescreveria
o `/target/debug/tessela` que as outras sessões usam, e o disco do volume
estava cheio.
