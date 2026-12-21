# Spike: um renderer GTK 4 ao lado do GPUI

Dezembro de 2026. Pergunta: um `Renderer` em gtk4-rs + gtk4-layer-shell
aguenta o contrato do Tessela (patches, `$bind`, `$fn`, superfícies de
layer-shell) e como ele se compara ao GPUI em fatos medidos, não em opinião?

## O que foi feito
- `crates/tessela-gtk` (≈1000 linhas; o `tessela-gpui` tem ≈6300) implementa
  `trait Renderer`. Fica atrás da feature `gtk` do `tessela-cli`, fora de
  `default-members`: o build padrão não muda. Com as duas features,
  `TESSELA_RENDERER=gtk` escolhe o GTK; só com `gtk`, ele é o renderer.
- **Retido de verdade** (ADR 0011): cada nó vira um widget GTK uma vez; um
  `Update` mexe só no widget dele, um `Children` reordena/insere/remove filhos
  sem recriar. O renderer guarda os props atuais de cada nó num `Rc<RefCell>`
  que os controladores de evento consultam na hora do evento, então
  `GestureClick`, `EventControllerScroll` etc. são presos uma vez só.
- Vocabulário: core inteiro (Row, Column, Text, Icon, Pill, Button, Progress,
  Spacer, Error) e, dos estilizados, `Box`, `Label`, `Input`, `Surface` e
  `Window`. O resto (`Image`, `Ring`, `Slider`, `Popup`, `TextArea`,
  `Markdown`, `Tree`) cai no fallback core que a camada de vista já oferece.
- Eventos: `onClick` (Button nativo e Box com `GestureClick`), `onPress`/
  `onRelease`, `onScroll` (`{delta: ±1}`), `Input` com `onChange`,
  `onSubmit` e `onKey` (cima/baixo/Tab/Esc/PgUp/PgDn, com `shift+`), e a regra
  de eco do ADR 0025.
- Uma barra em layer-shell (`Surface` → `gtk4-layer-shell`: âncoras, margens,
  zona exclusiva, camada, modo de teclado) e uma janela normal.
- `tools/wayland-test/gtkspike`: barra com Pill/Button/Text/Progress/Spacer
  e janela com `Input`, rótulos-eco e um `Box` clicável. O `vptr` ganhou
  `scroll N`.

## Funcionou no sway headless (Docker)
Dirigido com ponteiro e teclado virtuais, conferido pelo `devtools tree`:
- Barra ancorada em cima com zona exclusiva de 32 px (a janela começa em
  y=32), Pill alterna, Button conta, roda do mouse muda o `Progress`, Box
  clicável conta, `Input` recebe "olá mundo", Enter envia, Backspace apaga.
- **O bug que apareceu**: sem a regra de eco, um `value` atrasado do guest
  voltava ao campo no meio da digitação e o cursor pulava para o início
  ("olá mundo" virou "á mundool"). O GTK não resolve isso sozinho; a regra do
  ADR 0025 (um valor que o campo já disse ao guest é eco) foi portada em
  ~20 linhas e resolveu.

## Números
Tempo de execução: mesmo app (`gtkspike`, barra + janela), **mesmo binário
release** com os dois renderers (`TESSELA_RENDERER` escolhe), sway headless
com pixman no colima (6 CPUs, 8 GiB, aarch64), três rodadas alternadas.
Build: no Mac (M4 Pro, 12 núcleos), em diretórios `target` novos, porque o
disco do colima estava cheio; o crate do GPUI no Mac compila a plataforma
Metal, não a Linux.

| | GTK 4 | GPUI |
|---|---|---|
| Build limpo do crate do renderer, com dependências (debug) | 21 s, 724 MB de `target` | 23 s, 1,9 GB |
| Rebuild do CLI após tocar o renderer (debug) | 2 s | 2–3 s |
| Binário release do CLI (Mac, LTO fat, strip); sem renderer: 15,5 MB | 15,6 MB (+0,1 MB) | 22,7 MB (+7,2 MB) |
| Libs dinâmicas no Linux | libgtk-4 4.18 (11 MB) e mais 67, ≈40 MB com a libc; já estão em qualquer desktop GNOME | só as que o GPUI já pede (wayland, xkbcommon, fontconfig, freetype, carregador Vulkan) |
| RSS ocioso do processo principal (o worker do guest é 23 MiB nos dois) | 171 MiB (GL no llvmpipe); 52 MiB com `GSK_RENDERER=cairo` | 165–175 MiB (Vulkan no lavapipe) |
| CPU ociosa (30 s) | 0,17–0,23 % | 0,07–0,23 % |
| Primeiro quadro: início do processo → 1º buffer numa superfície | 109–136 ms | 162–176 ms |
| IME (fcitx5 pinyin, text-input-v3) no `Input` | funciona, sem código no renderer | funciona (ADR 0025, código próprio) |
| AT-SPI vê os widgets | sim, com papéis, nomes e ações | não vê nada |

- **Memória**: rodando sem renderer (`--headless`) o mesmo app ocupa 27 MiB.
  Os ≈145 MiB a mais são quase todos dos rasterizadores de software do Mesa
  (llvmpipe/lavapipe e o LLVM que eles mapeiam), iguais para os dois; o GTK
  no renderer cairo, que não passa pelo Mesa, fica em 52 MiB. Numa GPU de
  verdade os números mudam; aqui não dá para dizer qual toolkit gasta menos.
- **CPU ociosa** é a mesma: nenhum dos dois redesenha parado.
- **Primeiro quadro**: o GTK chega ≈50 ms antes, de forma consistente. Inclui
  subir o guest, igual nos dois.
- O binário de Linux com os dois renderers e sem LTO tem 46 MB.
- Para repetir: `tools/wayland-test/gtkspike/Dockerfile` (imagem com GTK e
  AT-SPI sobre a do harness), `measure.py gtk|gpui` (primeiro quadro, RSS,
  CPU) e `atspi.py` (árvore de acessibilidade).

### IME
O GTK 4 fala text-input-v3 direto no Wayland. Com o fcitx5 em pinyin:
digitar `nihao` mostra a pré-edição no campo e a janela de candidatos logo
abaixo dele (o GTK informa o retângulo do cursor); o guest continua vendo
`value=""` durante a composição (como manda o ADR 0025) e o espaço confirma
`你好`, que chega em `onChange`. Nada disso precisou de código no renderer.

### Acessibilidade
O AT-SPI enxerga a árvore inteira: `frame` por superfície, `button`
"◷ desligado" e "cliques 0" com a ação `click`, `label` com o texto,
`progress bar`, `text` para o `Input`. Pelo AT-SPI deu para apertar o botão
(`do_action`) e inserir texto no campo (`EditableText`), e o guest recebeu os
dois. O que falta é nosso, não do GTK: um `Box` com `onClick` aparece como
`panel` (precisaria de `set_accessible_role(Button)` e de um nome), e o campo
não tem nome acessível. No GPUI o AT-SPI não vê nada.

## O que seria difícil
- **Layout.** `gtk::Box` não é flexbox. Sem `justify`, `wrap`, `place`,
  tamanhos em porcentagem nem máximo; `width`/`height` viram
  `size_request`, que é mínimo. Só `grow` e alinhamento no eixo cruzado têm
  equivalente direto. Os dois renderers já desenham o mesmo app de jeitos
  diferentes (no GPUI o `Input` cresce e empurra os rótulos para o fim da
  janela; no GTK não). Fidelidade pediria um `gtk::LayoutManager` próprio
  (subclasse GObject) rodando o mesmo flexbox que o GPUI usa (taffy).
- **Estilo por nó.** GTK estiliza por CSS. Cor, fundo, borda, raio e hover
  por nó viraram um `CssProvider` por widget via `style_context().add_provider`,
  que está obsoleto desde o 4.10; o caminho "certo" é gerar classes e
  recarregar uma folha global. Funciona, mas cada mudança de prop é reparse de
  CSS. Partes internas (o preenchimento do `ProgressBar`) só se alcançam por
  seletor, e o tema Adwaita por baixo vaza (avisos de tamanho mínimo negativo,
  estilos de botão que precisam ser zerados).
- **Movimento (ADR 0021).** O `Slider` que ondula precisa de desenho livre a
  cada quadro: `gtk::DrawingArea` + cairo com `add_tick_callback` no frame
  clock resolve, mas é cairo em CPU, longe do pipeline de shaders do GPUI.
  Transições de cor e opacidade saem de graça do CSS (`transition`); largura,
  posição e painéis deslizando pedem `AdwAnimation` (libadwaita, mais uma
  dependência) ou animação manual no tick callback.
- **Componentes ricos (ADR 0026).** `TextArea` teria o `gtk::TextView`
  pronto (IME, desfazer, seleção, acessibilidade), mas aí o modelo de edição
  compartilhado de `tessela-view/edit.rs` fica de fora e o comportamento
  diverge do GPUI. `Markdown` vira `TextView` com tags ou `Label`s com markup
  Pango por bloco. `Tree` é `ListView` + `TreeListModel`, que exige itens
  GObject (subclasse ou `BoxedAnyObject`) e fábricas de linha: é o ponto onde
  o código Rust mais parece C com macros.
- **Arrastar para fora (ADR 0023)** fica **mais fácil**: `gtk::DragSource`
  com `gdk::FileList` já oferece `text/uri-list`, e a região de entrada da
  superfície (`gdk::Surface::set_input_region`) resolve o overlay que deixa o
  ponteiro passar. No GPUI isso exigiu patch no crate de plataforma
  vendorizado.
- **Ergonomia GObject em Rust.** Para o que o spike fez, aceitável:
  `connect_*` com closures, `clone()` manual de `Rc`s, `upcast`. Tudo que
  passa disso (layout manager, widget com `snapshot` próprio, modelos de
  lista) é subclasse GObject com `glib::wrapper!`, `#[glib::object_subclass]`,
  módulo `imp` e propriedades declaradas: muito boilerplate e erros de
  referência fraca/forte que o compilador não pega (ciclos de `Rc` em
  closures de sinais). E o GTK só roda na thread principal; os frames do host
  chegam por canal e são aplicados num `spawn_future_local`.
- **Devtools.** O inspetor do Tessela (caixas dos nós) é do GPUI; no GTK as
  coordenadas viriam do AT-SPI ou do `GtkInspector` (que já existe, com
  `GTK_DEBUG=interactive`).

## O que este spike não viu
Hyprland, GPU de verdade, teclado físico, IBus, foco de teclado em
layer-shell (o sway headless não dá), monitores múltiplos, escala
fracionária, tema claro, o `Input secret` com método de entrada, e o build
limpo no Linux.

## Recomendação
**Não trocar o GPUI pelo GTK agora.** O spike mostrou que o contrato do
Tessela cabe no GTK sem atrito: patches viram mudanças em widgets retidos,
`$bind` e `$fn` funcionam, layer-shell é uma chamada, e o resultado sobe
mais rápido, pesa 7 MB a menos no binário e compila no mesmo tempo. O que o
GTK dá de graça e o GPUI não tem é **acessibilidade** (AT-SPI completo) e um
**IME** que não precisou de nenhuma linha. Arrastar para fora também ficaria
mais simples.

Mas o que o Tessela já construiu em cima do GPUI é justamente o que o GTK faz
mal: layout flexbox fiel, estilo por nó, movimento calculado no renderer e os
componentes ricos com o modelo compartilhado de `tessela-view`. Chegar à
paridade é reescrever ≈6000 linhas, boa parte como subclasses GObject. Memória
e CPU, no que deu para medir, empatam.

- Manter `tessela-gtk` atrás da feature `gtk`, sem investimento, como prova de
  que o contrato não depende do GPUI.
- **Reabrir se acessibilidade virar requisito** (leitor de tela, controle por
  voz) ou se o GPUI travar de vez. Nesse caso, o primeiro passo é um
  `gtk::LayoutManager` que rode o mesmo flexbox do GPUI (taffy): é ele que
  decide se os dois renderers mostram o mesmo app. Só depois estilo, movimento
  e componentes ricos.
- Independente da troca: medir RSS numa GPU de verdade antes de concluir
  qualquer coisa sobre memória.
