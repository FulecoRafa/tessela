# Teste num Wayland de verdade, sem máquina Linux

Um sway headless (renderização por software, lavapipe no Vulkan) com teclado e
ponteiro virtuais. Serve para rodar um app Tessela e dirigi-lo de fora:
digitar, clicar, colar e ler o que o guest recebeu pelo devtools. Foi assim
que o `Input` (ADR 0025) foi verificado.

Não é o Hyprland nem um hardware de verdade: não há layer-shell com foco de
teclado, GPU ou teclado físico.

## Onde rodar
- **Docker (colima)**: rápido, mas o kernel da VM do colima tem Landlock ABI 4
  e um app `confined` precisa da 9. Rode com `TRUST=system`.
- **VM Lima com Fedora 44**: kernel atualizado (7.3.5, ABI 11), então roda
  confinado de verdade. O template `archlinux` não sobe no vz do Apple Silicon.

## Docker
```sh
docker build -t tessela-wl tools/wayland-test
docker run -d --name twl tessela-wl sleep infinity
# O colima só monta o $HOME: copie o código em vez de montá-lo.
git archive HEAD | docker exec -i twl sh -c 'mkdir -p /src && tar x -C /src'
docker exec twl sh -c 'cd /src && cargo build -p tessela-cli && cd tools/wayland-test/vptr && cargo build'
docker exec -d twl sh /src/tools/wayland-test/session.sh
```

## VM Lima
```sh
limactl start --name=tessela-ll --cpus=6 --memory=8 --disk=60 --mount-none --tty=false template:fedora-44
limactl shell tessela-ll sudo dnf -y upgrade kernel-core   # 6.19 tem ABI 7
limactl stop tessela-ll && limactl start tessela-ll
git archive -o /tmp/src.tar HEAD && limactl cp /tmp/src.tar tessela-ll:/tmp/src.tar
limactl shell tessela-ll sudo sh -c 'mkdir -p /src && tar xf /tmp/src.tar -C /src && sh /src/tools/wayland-test/vm-setup.sh'
limactl shell tessela-ll sudo sh -c 'export PATH=/root/.cargo/bin:$PATH CARGO_TARGET_DIR=/target; cd /src && cargo build -p tessela-cli && cd tools/wayland-test/vptr && cargo build'
limactl shell tessela-ll sudo sh -c 'nohup sh /src/tools/wayland-test/session.sh >/run/session.out 2>&1 &'
```

## Dirigir o app
Dentro do contêiner ou da VM, como root:
```sh
sh /src/tools/wayland-test/devices.sh      # depois da sessão, uma vez
sh /src/tools/wayland-test/app.sh          # ou TRUST=system sh …/app.sh
. /src/tools/wayland-test/h.sh
p move 640 160; p click                    # foca o primeiro campo
wtype "olá"; wtype -M ctrl -k a -m ctrl; wtype -M ctrl -k c -m ctrl
wl-paste -n; tree                          # área de transferência; o que o guest tem
```
- `p` escreve no `vptr`, um cliente que segura um ponteiro virtual
  (`move X Y`, `down`, `up`, `click`, `scroll N`; `down`, `up` e `click` aceitam
  `right` ou `middle`). Para achar as coordenadas de um nó, use
  `tessela devtools highlight window <id>` e depois `devtools node window <id>`.
- O `wtype` junta argumentos de texto com espaço: use `-k` por tecla.
- O `wl-copy` deixa um processo servindo a seleção: redirecione a saída dele,
  senão o `limactl shell` ou o `docker exec` não volta.
- Teclas mortas: `wtype -k dead_acute -k e`.
- Método de entrada: `sh …/ime.sh` sobe o fcitx5 com pinyin, que fala com o
  app (text-input-v3) pelo input-method-v2 do sway. `fcitx5-remote -o` liga,
  `-c` desliga.
- `grim /tmp/s.png` tira uma captura da tela.

## Paridade GPUI × GTK (ADR 0034)

`parity/` tem um app TSX que usa todo tipo, prop e evento do vocabulário
(uma seção por frente, de A a F) e um harness que o roda duas vezes no sway
do Docker, com `TESSELA_RENDERER=gpui` e com `gtk`, e compara.

```sh
tools/wayland-test/parity/parity.sh            # todas as seções
tools/wayland-test/parity/parity.sh B          # só a seção da frente B
SECTIONS="A C" PX=2 tools/wayland-test/parity/parity.sh
RENDERERS=gtk tools/wayland-test/parity/parity.sh B   # refaz só o GTK, contra o último GPUI
```

Roda do Mac. Cria (ou reusa) o contêiner `tparity` da imagem `tessela-gtk`,
com os volumes `tessela-target` e `tessela-cargo`, e não constrói imagem nenhuma.
O binário é `PARITY_BIN` (padrão `/target/debug/tessela`, que precisa dos
dois renderers: `cargo build -p tessela-cli --features gpui`). Dê a ele um nome próprio com um hard link, para que o build de
outra sessão não o troque no meio da execução:
`docker run --rm -v tessela-target:/target tessela-gtk ln -f /target/debug/tessela /target/parity/tessela-spike`,
depois `PARITY_BIN=/target/parity/tessela-spike`.
A saída fica em `parity/out/` (fora do git): `report.md` e, por renderer e
seção, `dump.json` (árvore, caixas, passos), `screen.png` e `app.log`.
Uma execução troca só as seções que rodou; o relatório junta o que houver.
O GPUI mede um popup e uma Surface na camada `overlay` em coordenadas de
tela, porque os desenha numa superfície do tamanho da tela; o runner leva
isso em conta. Um alvo que não existia na primeira medição (o conteúdo de um
Popup aberto) é medido de novo na hora do passo.

Cada seção é uma execução à parte do app. `runner.py` reescreve
`app/src/only.ts` com a seção e, fora da E, tira do `tessela.toml` a barra e o
painel. Para cada uma:

1. mede a caixa de cada nó na tela. GPUI: `devtools highlight` + `node`.
   GTK: AT-SPI (desde o layout em taffy, as extensões já incluem o padding
   dos ancestrais). Um Box é um
   painel sem nome no AT-SPI; a caixa dele é *estimada* pela união do que foi
   medido dentro, e só serve de alvo, não entra na comparação;
2. tira um `grim`;
3. toca `inputs/<seção>.txt` e guarda o que cada passo acrescentou aos logs
   (`log`, `bar-log`, `panel-log`, rótulos em que todo nó interativo ecoa seus
   eventos).

O relatório lista:
- as caixas que diferem mais de `PX` px (4 por padrão);
- os tipos que o GTK rebaixa ao núcleo (lido do registro em
  `crates/tessela-gtk/src/kinds/`);
- os nós sem caixa no GTK;
- as props do vocabulário que o app não usa;
- os eventos passo a passo, lado a lado.

### Um vídeo do GTK

`tour/tour.py` roda as seções no GTK (ou no GPUI, com `R=gpui`) tocando
`tour/inputs/<seção>.txt` mais devagar, com o ponteiro deslizando e a
digitação com intervalo, e grava quadros com `grim` (a imagem não tem
gravador de vídeo nem JPEG):

```sh
docker cp tools/wayland-test/parity/tour tparity:/src/tools/wayland-test/parity/tourdir
docker exec -e PARITY_BIN=/target/parity/tessela-gtko tparity \
  python3 /src/tools/wayland-test/parity/tourdir/tour.py /run/tour A,B,C,D,E,F
docker cp tparity:/run/tour /tmp/tour
```

Os quadros se chamam pelo instante em ns; o último de cada seção pode sair
cortado (descarte o PNG que não termina em `IEND`). No Mac, o demuxer
`concat` do ffmpeg com a duração de cada quadro tirada dos nomes monta o
vídeo. O slider de onda do app é estático de propósito (`speed={0}`, sem
`onChange`), para as capturas compararem.

### Uma frente, a sua seção

- Escreva na sua seção, `app/src/sections/<letra>.tsx`. Use chaves com o
  prefixo da letra e mande cada evento para `log.on(chave, evento)`. Um nó sem
  chave é comparado pelo caminho na árvore, que muda quando você insere algo.
- Os passos ficam em `inputs/<LETRA>.txt`, um por linha (`#` comenta). O alvo
  é a chave do nó; o clique cai no meio da caixa dele:
  - `click`, `rclick`, `mclick`, `press` (aperta e fica) `CHAVE`; `release`;
  - `scroll CHAVE N` (N > 0 é para baixo);
  - `clickrel CHAVE FX FY` (clique numa fração da caixa);
  - `drag CHAVE F` (de 2% a F da largura, como num slider);
  - `dragby CHAVE DX DY`;
  - `hover CHAVE`, `move X Y`, `wait MS`;
  - `type TEXTO` e `key ESPEC` (ESPEC: `Return`, `ctrl+n`, `shift+Tab`…);
  - `pick CHAVE` (o picker do devtools, só no GPUI).
- Rode `parity.sh <LETRA>`. Depois de mexer só no renderer GTK, basta
  `RENDERERS=gtk parity.sh <LETRA>`.
- Validar a árvore sem Wayland, no Mac: copie `app/` para `<dir>/parity` com
  `trust = "system"` e rode
  `TESSELA_SYSTEM_APPS=<dir> target/debug/tessela run <dir>/parity --headless --seconds 1`.
  Árvore inválida aparece como `WARN invalid view tree`.

Armadilhas:
- O `pkill -x` casa o nome do processo, cortado em 15 caracteres. Por isso o
  runner mata `basename $PARITY_BIN`, não `tessela`.
- O app traz `[theme.dark]` próprio: sem tema, toda cor `$nome` sai magenta.
- O `vptr` ganhou `down|up|click right|middle`.

### Primeiro relatório (spike GTK, 2026-12-21)

Spike `e374264` (binário em `/target/parity/tessela-spike`), todas as seções,
`PX=4`. O relatório completo sai em `parity/out/report.md` (não versionado).

| seção | nós | caixas GPUI | caixas GTK (AT-SPI + estimadas) | comparadas | diferem | eventos iguais |
|---|---|---|---|---|---|---|
| A | 95 | 95 | 52 + 34 | 52 | 51 | 10/14 |
| B | 16 | 16 | 10 + 5 | 10 | 8 | 7/18 |
| C | 30 | 30 | 21 + 7 | 21 | 19 | 0/5 |
| D | 13 | 13 | 16 + 9 | 3 | 0 | 1/7 |
| E | 22 | 21 | 10 + 7 | 10 | 6 | 5/11 |
| F | 14 | 14 | 2 + 4 | 2 | 0 | 2/3 |

No GTK, Image, Ring, Slider, Popup, TextArea, Markdown e Tree chegam
rebaixados (viram Text, Progress, Spacer ou Column), e a árvore do devtools
já mostra o rebaixamento: D tem 13 nós num renderer e não no outro por isso.

O que o relatório mostra, por frente:

- **A, layout e estilo.**
  - A janela do GTK tem 1402 px numa tela de 1280: uma Row que transborda não
    quebra a linha (no GPUI quebra).
  - O GTK ignora `width` em %, `justify: between`, `maxWidth` do Label,
    `wrap` + `lines`, `maxHeight` + scroll e `place`.
  - O Pill inativo fica sem fundo, e `opacity` some com o texto.
  - Pesos de fonte: o GTK os desenha, e o GPUI desenha todos iguais.
  - Icon não tem caixa no AT-SPI.
  - Eventos: o GTK manda `onRelease` em todo clique, e o GPUI nunca loga
    `.release`. Scroll e cliques em Box (esquerdo, direito, do meio,
    aninhado) batem.
- **B, texto.**
  - O Input controlado perde o texto no GTK: cada change traz só o
    caractere novo, e BackSpace dá `""`.
  - `ctrl+n` não chega como `onKey`.
  - Clicar na TextArea (rebaixada) não lhe dá foco.
  - Os Inputs têm 150 px de largura no GTK e 374–439 no GPUI.
  - Senha e maiúsculas batem.
- **C, valores.**
  - O Slider rebaixado não recebe nada no GTK: nem clique, nem arrasto,
    nem scroll.
  - O filho do Ring (`c-ring-child`) some da árvore do GTK.
- **D, conteúdo.** A Tree rebaixada não dá `select`, `toggle` nem `open`
  no GTK.
- **E, superfícies.**
  - O botão do Popup responde nos dois.
  - Depois dele os dois divergem. No GPUI, `Escape` não fecha o Popup, e o
    clique seguinte vira `e-popup.dismiss`. No GTK, o Pill, o botão e o
    scroll da barra param de responder.
  - O arrasto fora do painel o dispensa no GPUI (`panel.dismiss`). No GTK,
    nada acontece.
  - O GPUI loga `ERROR window not found` ao abrir o Popup.
  - A barra e o painel, como Surface, não têm caixa no AT-SPI.
- **F, devtools.**
  - Pick só existe no GPUI, e lá acha os nós certos.
  - No GTK o clique do pick cai no nó como clique comum.
  - As Boxes puras de F não têm caixa no AT-SPI.

Props do vocabulário que o app não usa: as de `Error` (só o host cria) e
`autofocus` da TextArea.

Avisos dos dois lados, por causa do ambiente e não do renderer:
`Received keymap format NoKeymap` (o wtype reinicia o teclado virtual) e a
fonte `monospace` ausente na imagem.
