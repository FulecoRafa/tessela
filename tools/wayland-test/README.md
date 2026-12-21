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
  (`move X Y`, `down`, `up`, `click`, `scroll N`). Para achar as coordenadas de um nó, use
  `tessela devtools highlight window <id>` e depois `devtools node window <id>`.
- O `wtype` junta argumentos de texto com espaço: use `-k` por tecla.
- O `wl-copy` deixa um processo servindo a seleção: redirecione a saída dele,
  senão o `limactl shell` ou o `docker exec` não volta.
- Teclas mortas: `wtype -k dead_acute -k e`.
- Método de entrada: `sh …/ime.sh` sobe o fcitx5 com pinyin, que fala com o
  app (text-input-v3) pelo input-method-v2 do sway. `fcitx5-remote -o` liga,
  `-c` desliga.
- `grim /tmp/s.png` tira uma captura da tela.
