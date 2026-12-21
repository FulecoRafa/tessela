# 0034 — GTK 4 como renderer principal

## Contexto
O `tessela-gpui` (≈6300 linhas, mais ≈5300 do devtools gráfico em
`apps/tessela/src/devtools_ui`) depende de um fork vendorizado do GPUI. Esse fork
não tem acessibilidade e só ganhou IME e arrastar para fora com patches nossos
na plataforma. Em dezembro de 2026 comparamos as alternativas:
- **GTK 4**: é a única que junta layer-shell maduro (gtk4-layer-shell),
  text-input-v3, AT-SPI e API estável.
- **Masonry + vello_cpu**: fica em segundo, a umas 9–12 semanas de trabalho.
- **iced**: sem a11y e com relayout inteiro a cada mudança.
- **Descartadas**: Slint, Qt, Flutter, egui, Odin/Zig e SwiftUI.

O spike `docs/spikes/gtk4-renderer.md` (branch
`claude/infallible-newton-bb7576`) já roda um app em GTK 4. Ele mostrou que o
renderer retido (ADR 0011) se encaixa bem e que o IME e o AT-SPI funcionam sem
código nosso. Mostrou também dois buracos, layout e estilo:
- `gtk::Box` não é flexbox;
- o estilo por nó via `CssProvider` por widget está obsoleto.

## Decisão
- **`tessela-gtk` passa a ser o renderer principal**, com paridade total com o
  `tessela-gpui` antes de virar o padrão. Até lá, os dois convivem:
  - a feature `gtk` liga o GTK;
  - `TESSELA_RENDERER=gtk|gpui` escolhe o renderer quando as duas estão ligadas.
- **Quando a paridade estiver completa**, verificada pela lista abaixo e pelo
  app de paridade no harness:
  - `gtk` entra em `default`;
  - o GPUI fica opcional por um ciclo;
  - depois o GPUI sai.
- **O layout é o mesmo do GPUI.** Um `gtk::LayoutManager` próprio roda flexbox
  com taffy. A ideia é que o mesmo app tenha as mesmas caixas nos dois
  renderers, e não "parecido".
- **O estilo continua sendo dados**, como diz o ADR 0015 ("nunca CSS"). O
  renderer traduz os props para classes geradas numa folha global e zera o que
  o Adwaita põe por baixo. O guest nunca escreve CSS.
- **Os modelos que não dependem de renderer continuam em `tessela-view`**:
  `edit.rs`, markdown em blocos e árvore em linhas (ADR 0026). Um widget GTK
  pronto (`TextView`, `ListView`) só é usado se o comportamento sair idêntico ao
  desses modelos, com os mesmos testes. Se não sair, o widget é próprio e roda
  sobre o modelo, com `gtk::IMMulticontext` para o IME.
- **A acessibilidade vem junto.** Ela não existe no GPUI, então não é
  "paridade", mas um `Box` com `onClick` ganha papel `Button` e um nome, e
  campos ganham nomes acessíveis. É barato e foi um dos motivos da escolha.

## Lista de paridade
Cada item vale para os dois renderers. A tabela diz a frente de trabalho
(sessão) dona de cada um.

| Área | Itens (ADR) | Frente |
|---|---|---|
| Base | reconciliador retido, registro por tipo, ponte de frames, `TESSELA_FRAME_STATS`, `TESSELA_DEV_PLACEMENT` | A |
| Layout | Row, Column, Spacer; `Box` `direction` `wrap` `gap` `padding` `align` `justify` `width` `height` `minWidth` `maxWidth` `maxHeight` `grow` `place` `scroll` (0015) | A |
| Estilo | `bg` `border` `radius` `opacity` `hoverBg` `hoverOpacity` `tooltip`; tokens `$…` claro/escuro; `Tone`; paleta Ayu padrão | A |
| Core | Text, Icon, Pill, Button, Progress, Error; `Label` `text` `color` `size` `font` `maxWidth` `wrap` `lines` | A |
| Eventos | `onClick` `onPress` `onRelease` `onScroll` em qualquer nó | A |
| Campo | `Input` `value` `placeholder` `size` `color` `autofocus` `secret`; `onChange` `onSubmit` `onKey`; regra de eco; desfazer e refazer; seleção por palavra e linha; área de transferência; IME text-input-v3 (0025, 0026) | B |
| TextArea | `rows`, quebra de linha, Ctrl+Enter, cima/baixo pela linha desenhada, cursor visível (0026) | B |
| Medidores | `Slider` `value` `width` `thickness` `color` `track` `step` `rate` `at` `wave` `wavelength` `speed`, `onChange`/`onCommit`; `Ring` `value` `size` `thickness` `color` `track` (0021) | C |
| Imagem e fontes | `Image` `src` `size` `opacity` `radius` `fit`; svg; fontes do projeto e aviso de fonte ausente (`check_font`); fonte de ícones | C |
| Ricos | `Markdown` `source` `size` `color`, links; `Tree` `items` `selected` `size` `iconFont` `autofocus` e teclado (0026) | D |
| Superfícies | `Surface` `anchor` `width` `height` `margin` `exclusive` `visible` `keyboard`; `Window` `title` `width` `height` `minWidth` `minHeight` `visible`; `Popup` `open` `anchor` `width` `height`; painéis por cima da barra e espaço reservado (`reserved(except)`); `raise`; foco; vários slots (0020) | E |
| Arrastar | `Box drag` para fora com `text/uri-list` e região de entrada (0023) | E |
| Devtools | `InspectCommand::Highlight`/`Pick`, `RenderProbe`, `WindowInfo`; o devtools gráfico (`devtools_ui`) rodando sem GPUI (0019) | F |
| Harness | app de paridade que usa cada tipo e cada prop; o harness do sway no Docker roda o app nos dois renderers e compara as caixas e capturas de tela; `marathon --gtk` | G |

## Como o trabalho se divide
- **A (base)**: feita no branch do spike. Divide `ui.rs` em módulos e cria o
  registro por tipo, de modo que um tipo novo seja um arquivo mais uma linha.
  Inclui o layout em taffy e o estilo por classes.
- **B a F**: saem do commit da base, uma sessão por frente, cada uma no próprio
  worktree e nos próprios arquivos.
- **G**: começa logo, porque o app de paridade não depende do renderer.

Os branches se juntam quando cada frente passa no harness.

## Estado em 21 de dezembro de 2026
As frentes A a G estão juntas no `master`. O `tessela-gtk` tem os 21 tipos do
vocabulário nativos (nenhum rebaixado ao núcleo), e um build só com a feature
`gtk`, sem GPUI, roda o app de paridade inteiro.

O app de paridade, no harness do sway no Docker, dá:
- **eventos:** 56 de 58 passos iguais. Os dois que diferem são do GPUI:
  - o eco do campo `b-upper` chega com outro tempo;
  - um clique rápido no `Slider` não dispara `onCommit`, porque o listener do
    GPUI só existe depois do paint.
- **caixas:** as seções B a F ficam dentro de 4 px. Na A, toda `Label` do GTK
  tem 20 px de altura contra 19 no GPUI, e a diferença acumula descendo a
  coluna. O `Progress` com rótulo difere só na medição (o AT-SPI mede a
  barra); as capturas de tela são iguais.

Depois disso, no branch `claude/gtk-gaps`:
- **altura de linha:** a `Label` mede 19 px nos dois renderers. A seção A caiu
  de 39 caixas diferentes para 7 (`Progress` e pesos de fonte);
- **`opacity` num `Box`:** esmaece cada filho, como no GPUI, e o texto não
  escurece mais;
- **`Box height={N}`:** não cresce mais até o conteúdo;
- **acessibilidade:** `Icon`, `Spacer`, `Box` com tooltip, `Markdown` e
  `Tree` aparecem no AT-SPI com papel e nome;
- **devtools GTK:** tem os painéis Network e Application;
- **`motion.rs`:** está em `tessela-view`, usado pelos dois renderers.

Verificado no harness:
- **`Tree`:** PageUp/PageDown andam uma página, Home/End vão às pontas, e a
  lista rola até o item escolhido.
- **`Slider` com `rate`/`at`:** o nível avança. Antes ele parava no primeiro
  passo: o timeout do glib dispara um pouco antes do `tick_due` do
  `claim_tick`.
- **esquema claro:** o ajuste `global.colorScheme` troca as cores do tema e
  `ctx.colorScheme()` na hora, e volta ao escuro.
- **HiDPI:** com o output do sway em escala 2 e 1,5, texto e formas saem
  nítidos e a barra reserva 32 px lógicos.
- **`TESSELA_DEV_PLACEMENT`:** no GTK a barra não reserva espaço. O GPUI, no
  mesmo cenário, ainda reserva.
- **`raise`:** o GTK pede `xdg_activation_v1.activate` ao receber um intent,
  como deve. O sway não muda o foco, porque o token não tem serial de entrada.
  O GPUI faz o mesmo. Falta ver num compositor que aceite.

**O `gtk` é o padrão** desde 21 de dezembro de 2026:
- `cargo build -p tessela-cli` dá um binário só com GTK, sem GPUI nem wgpu;
- `--no-default-features --features gpui` dá o GPUI;
- com `--features gpui`, os dois entram, o GTK é o padrão e
  `TESSELA_RENDERER=gpui` escolhe o GPUI (no `run` e no `devtools ui`);
- o RPM `tessela` é o GTK e substitui o `tessela-gtk` da 0.1.0-2; o GPUI é o
  `tessela-gpui` (`--with gpui`). A fórmula do Homebrew usa o GTK.

O GPUI fica por mais uma versão e depois sai do workspace. Ainda falta testar
em hardware real: GPU (não llvmpipe), IME com fcitx5, leitor de tela (Orca),
vários monitores e um compositor que aceite o `raise`.

**Devtools (frente F).** A janela gráfica é gtk4-rs
(`apps/tessela/src/devtools_gtk/`), não um app do vocabulário. A ferramenta não
pode depender do renderer que diagnostica, e as listas longas precisam do
`ListView` virtualizado. A lógica sem toolkit ficou em `devtools_model.rs` e
`devtools_link.rs`, usada pelas duas janelas. Detalhes em
`docs/spikes/devtools-on-gtk.md`.

**Movimento.** O custo do `Slider` com onda em CPU foi medido no harness
(llvmpipe): ≈17% de CPU no GTK contra ≈172% no GPUI.

## Consequências
- O GTK 4 (e o gtk4-layer-shell) passam a ser dependências de sistema do
  Tessela no Linux. No macOS o GTK roda via Homebrew sem layer-shell, e um
  `Surface` abre como janela comum. É o bastante para desenvolver, não para a
  shell.
- O devtools gráfico foi reescrito em gtk4-rs (ver o estado acima). Enquanto o
  GPUI existir, há duas janelas sobre o mesmo modelo.
- O ADR 0005 (renderer plugável) continua valendo: o TUI e o headless não mudam.
- **Movimento**: o `Slider` com onda passa a desenhar em CPU (cairo ou
  `snapshot` com GSK). Medido, custa menos que no GPUI (ver o estado acima).
