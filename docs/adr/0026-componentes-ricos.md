# 0026 — Componentes ricos: `TextArea`, `Markdown` e `Tree`

## Contexto
Um app de notas e um navegador de arquivos pediam o que o vocabulário não tinha:
um campo de várias linhas, um documento para ler e uma árvore que abre. O
Fuchico (app de notas em GPUI) já tinha os três, escritos contra o gpui-pre
0.3.9 e presos ao estado do próprio app. Tessela usa `gpui-unofficial =1.23.2`,
o guest é confinado e atrasado (ADR 0025), e qualquer renderer precisa mostrar
alguma coisa no lugar de um componente que não desenha.

Ficaram de fora do porte: modo Helix/vim, mermaid e excalidraw.

## Decisão
- **Um grupo novo, `rich`** (`tessela-view/src/rich.rs`), ao lado dos primitivos
  estilizados (ADR 0015): `TextArea`, `Markdown` e `Tree`. Não são core: cada um
  tem fallback em componentes core, então o terminal e o headless mostram algo.
  Só o GPUI os desenha. O vocabulário padrão passa a ser core ∪ styled ∪ rich.
- **O modelo é independente do renderer, em `tessela-view`.** O que cada tecla
  faz, o que um clique seleciona, como o markdown vira blocos e como a árvore
  vira linhas fica lá, sem GPUI nem pixels, com testes próprios. O
  `tessela-gpui` só põe em volta desenho, foco, ponteiro e rolagem. Nada
  depende de crates do Fuchico: o código foi portado, não importado.
- **Props seguem a regra de sempre**: handlers em snake_case (`on_link`), que o
  JSX escreve `onLink`; o resto em camelCase (`iconFont`).

### `TextArea`
- Mesmo modelo de edição do `Input` (`edit.rs`) e o mesmo estado, handler e
  listeners no GPUI. Muda só o elemento que desenha (`area.rs`): linhas
  quebradas, cima/baixo pela coluna das linhas desenhadas, roda do mouse e o
  cursor sempre visível depois de uma ação do usuário.
- Enter quebra a linha; **Ctrl+Enter envia** (`onSubmit`; Command+Enter no
  macOS). Tab, Escape e os atalhos que não são do campo vão para `onKey`; cima,
  baixo e Page Up/Down andam no texto.
- `rows` é a altura mínima, em linhas (3); a área cresce com o contêiner.
- O que o `Input` ganhou junto, para os dois campos:
  - desfazer e refazer, em passos de uma palavra, uma sequência de apagadas ou
    uma colagem, com teto de 200 passos e 8 MiB, e que nunca desfazem um
    `value` vindo do guest;
  - duplo clique seleciona palavra, triplo a linha, e o arrasto depois deles
    continua por essa unidade;
  - cursor piscando (500 ms) só com foco, no relógio do executor para que os
    testes o movam, e os redesenhos param quando o foco sai.
- Superfície ou popup com `TextArea` pede o teclado como pede com `Input`.
- Fallback: as linhas do texto em `Text` (ou o placeholder, apagado).

### `Markdown`
- Somente leitura. `source` é CommonMark com tabelas, tachado, listas de
  tarefas, sobrescrito e subscrito, lido pelo `pulldown-cmark` (sem features
  padrão) em `tessela-view`; todo renderer lê os mesmos blocos. O GPUI guarda os
  blocos por nó e só lê de novo quando a fonte muda.
- **Nada sai do texto.** Um clique num link manda `on_link { href }` ao guest e
  mais nada: o renderer nunca abre URL. Imagens não são buscadas (aparece a
  descrição), HTML aparece como texto, e uma fonte acima de 256 KiB é cortada
  numa linha.
- Código em fonte monoespaçada: Menlo no macOS, `monospace` nos outros.
- Fallback: uma coluna de `Text`, uma por linha, com os títulos em destaque e o
  que é secundário (código, regras) apagado.

### `Tree`
- `items` é uma lista de `{ id, label, icon?, detail?, children?, branch?, open? }`,
  um tipo de prop novo (`Items`), conferido no schema: até 100 000 itens e 64
  níveis.
- O modelo (`tree.rs`) achata o que está aberto em linhas e tem as teclas do
  explorer do Fuchico: cima/baixo andam; direita abre o ramo ou entra nele;
  esquerda fecha ou vai ao pai; Enter abre a folha ou alterna o ramo; Home, End
  e Page Up/Down saltam; digitar acha a linha pelo começo do rótulo (o que foi
  digitado vale por 700 ms).
- **O renderer guarda o que está aberto e o cursor.** O que o guest diz (`open`
  de um item, `selected` da árvore) é seguido quando muda, e não quando a mesma
  palavra chega de novo: a mesma regra do eco do `value` no `Input`. Cada
  mudança vai para `on_toggle { id, open }`, `on_select { id }` e
  `on_open { id }`.
- Um clique seleciona; num ramo, também alterna; numa folha, o duplo clique abre.
- `branch: true` sem `children` é um ramo ainda não carregado: o guest lista
  quando ouve `on_toggle` aberto e manda os filhos no próximo frame.
- O GPUI desenha as linhas num `uniform_list`: com milhares de itens, só as
  linhas à vista têm layout, e uma tecla que move o cursor rola até ele.
  `iconFont` escolhe a fonte dos ícones (os glifos Phosphor do kit, por exemplo).
- Fallback: linhas de `Text` recuadas, com ▾/▸ conforme os itens dizem, e a
  selecionada em destaque.

### Widgets (ADR 0024)
O vocabulário restrito de um widget ganha só o `Markdown`: ele é lido, não toma
teclado nem foco exclusivo, não abre popup nem arrasta, e o `on_link` é
reescrito numa ação do módulo `widgets`, como o `on_click`, então só volta ao
processo do próprio widget. O renderer remoto manda o `Markdown` como ele
mesmo, porque o fallback (`Text`, `Column`) não passaria. **`TextArea` fica de
fora** porque pede o teclado, e **`Tree` também**, porque toma foco e teclas (e
os itens, objetos, não passam pela regra de props simples).

### Devtools
Os três são nós como os outros: `tree`, `find` e `node` os mostram com props e
handlers, e `click --handler` manda `change`, `submit`, `link`, `toggle`,
`select` ou `open` com o payload que se quiser.

## Consequências
- `examples/notes` escreve num `TextArea` e mostra cada nota em `Markdown`, com
  o link virando um aviso. `examples/files` mostra a pasta como `Tree`, listando
  cada subpasta na primeira vez que ela abre. Os dois foram conferidos no Mac
  pelo devtools.
- As linhas de uma `Tree` não são nós: o devtools não clica numa linha
  específica, só manda os eventos da árvore. Destacar uma linha também não dá.
- Ficam de fora:
  - no `Markdown`: selecionar e copiar texto, imagens, realce de sintaxe, notas
    de rodapé e âncoras internas;
  - na `Tree`: seleção múltipla, arrastar, renomear no lugar e menu de contexto
    por linha;
  - no `TextArea`: as mesmas lacunas do `Input` (ADR 0025), mais busca e
    números de linha.
- **Linux não verificado.** O porte foi feito e testado num Mac: testes na
  plataforma headless do GPUI e os exemplos rodando de verdade. Quebra de linha
  e composição do `TextArea` no Wayland (text-input-v3, IBus/fcitx), a fonte
  `monospace` do `Markdown` e a rolagem da `Tree` no Hyprland ainda precisam ser
  experimentadas lá.
