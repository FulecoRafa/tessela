# 0031 — Backend GNOME: uma extensão do Shell como anfitriã das superfícies e backend de janelas

Estado: proposta. Nada foi implementado nem rodado num GNOME. As afirmações sobre o
Mutter e o GNOME Shell vêm da documentação deles e precisam ser conferidas no spike
(veja [Validação](#validação)).

Complementa as ADRs [0005](0005-renderer-como-contrato.md),
[0024](0024-ecossistema-broker-e-confinamento.md) e
[0029](0029-integracao-com-o-sistema.md).

## Contexto

A ADR 0024 pôs o Tessela sobre Wayland com `zwlr_layer_shell_v1` e deixou o GNOME
de fora para barras, launchers e painéis. Ela também pediu que janelas, workspaces e
atalhos globais ficassem atrás de um provider oficial, com o Hyprland como primeiro
backend, e que o segundo backend entrasse quando alguém precisasse (ADR 0006). O
GNOME é esse alguém.

O que o Tessela pede do compositor hoje:

- **Superfícies.** Toda `Surface`, todo `Popup` e todo overlay que fecha com um clique
  fora é uma janela layer-shell (`crates/tessela-gpui/src/shell.rs`, `options`). O
  Mutter não oferece o protocolo. Há relatos de suporte experimental a partir do
  Mutter 47, de uma fonte só e de terceiros; a issue
  [mutter#973](https://gitlab.gnome.org/GNOME/mutter/-/issues/973) é o pedido.
- **Janelas e workspaces.** O módulo `hyprland` (`crates/tessela-desktop/src/hypr.rs`)
  lê os sockets do Hyprland. O GNOME não tem IPC público para isso:
  `org.gnome.Shell.Eval` está desligado e `org.gnome.Shell.Introspect` só responde a
  chamadores permitidos (o portal do GNOME).
- **Teste sem tela.** `--nested` sobe um sway (`apps/tessela/src/nested.rs`).

O resto já tem caminho, mas não foi visto num GNOME:

- Janelas normais (`Window`) são xdg_toplevel, que o Mutter desenha como qualquer app.
- MPRIS, UPower, NetworkManager, Secret Service (gnome-keyring) e o portal
  (xdg-desktop-portal-gnome) são os backends Linux da ADR 0029 e da ADR 0028.
- O xdg-activation, com que o Tessela pede foco para a janela de um intent.

O GNOME estável é o 51 (setembro de 2026), e desde o 50 o X11 saiu de vez. X11 não é
caso a considerar. Uma extensão também não pode acrescentar protocolos Wayland ao
Mutter: o layer-shell não vem por ela.

## Decisão

### Uma extensão do GNOME Shell, pequena, como único ponto de contato

O Tessela continua sem falar com o compositor (ADR 0024). No GNOME, quem fala é uma
extensão do GNOME Shell, `tessela@tessela`, entregue com o Tessela. Ela faz duas
coisas e nada mais:

1. hospeda as superfícies de **um** projeto, a shell do usuário;
2. serve o backend GNOME do provider oficial de janelas e workspaces.

A extensão não desenha a UI de ninguém. O GPUI continua sendo o único renderer
gráfico, e TextArea, Markdown, Tree e o movimento da ADR 0021 funcionam sem
reimplementação.

**Alternativa recusada por ora: um renderer em GJS/St dentro do Shell**, recebendo os
`Frame`s pelo socket. Daria aparência nativa e reserva de espaço trivial
(`Main.layoutManager.addChrome` com `affectsStruts`), mas obrigaria a reimplementar o
vocabulário em JavaScript, a seguir as quebras de API do Shell a cada versão e a
rodar o reconciliador na thread principal do compositor. Ela volta à mesa com o modo
remoto da fase 3, quando o `Frame` já for protocolo e houver mais de um renderer
remoto para justificar.

**Alternativa a conferir antes de tudo: layer-shell no Mutter.** Se a versão alvo
oferecer `zwlr_layer_shell_v1`, as superfícies funcionam sem a extensão e esta seção
se reduz ao backend de janelas. O spike confere isso primeiro.

### Superfícies: a shell como cliente confiável

Só o projeto que tem `Surface`s precisa de posição privilegiada; apps comuns abrem
`Window`s e widgets são desenhados dentro da superfície de quem os mostra (ADR 0024).
Então a extensão hospeda um projeto só, o que o usuário escolhe nas preferências dela.

- **A extensão inicia a shell** com `Meta.WaylandClient` (`new_subprocess`): o Mutter
  cria um socket só para aquele processo e o entrega em `WAYLAND_SOCKET`. Assim
  `owns_window` prova que uma janela é da shell, e nenhum outro cliente vira barra só
  por dar o `app_id` certo.
- **Cada superfície abre como xdg_toplevel sem borda**, com um `app_id` e um título que
  dizem qual superfície é e com que âncoras, tamanho, margens, camada, zona exclusiva e
  teclado ela pede. O canal exato é do spike: título codificado, um objeto D-Bus que a
  shell publica, ou os dois.
- **A extensão aplica a posição** como o layer-shell aplicaria (o mesmo cálculo de
  `crates/tessela-gpui/src/layer.rs`, que hoje serve o macOS), mantém a janela acima,
  em todos os workspaces, fora da lista de janelas e do alt-tab
  (`hide_from_window_list`), e reserva o espaço da zona exclusiva.
- **No GPUI**, o `Placement` ganha no Linux o caminho que o macOS já tem (janela comum
  posicionada como layer-shell), escolhido quando o compositor não oferece o protocolo.
  O dismiss por clique fora, que hoje é um overlay do tamanho da tela, vira um aviso da
  extensão: ela vê o clique fora da janela e o manda à shell.
- **Teclado.** `keyboard="exclusive"` (launcher) vira um pedido de foco que a extensão
  atende ativando a janela; `on-demand` é o foco comum de uma janela.

O `make_dock` do `Meta.WaylandClient` resolveria camada e lista de janelas de uma vez,
mas o [MR que o adiciona](https://gitlab.gnome.org/GNOME/mutter/-/merge_requests/3381)
ainda é rascunho. Esta ADR não depende dele.

### Janelas e workspaces: o provider oficial, com dois backends

Este é o contrato que a ADR 0024 pediu. O GNOME o torna necessário agora:

- **Um provider oficial**, `provider:windows`, com os tópicos `windows`, `workspaces`
  e `focused` e os métodos `focus`, `close` e `switchWorkspace`, com permissões como as
  da ADR 0029 (`windows.read`, `windows.control`). O vocabulário sai do que o módulo
  `hyprland` e o farol já usam.
- **Backend Hyprland:** `hypr.rs` e `farol/core/src/platform/hyprland.rs` viram esse
  backend, como a ADR 0024 pediu. O módulo `hyprland` continua para quem precisa do
  que é só do Hyprland (`dispatch`, layout de teclado), atrás da mesma capacidade.
- **Backend GNOME:** a extensão exporta no barramento de sessão uma interface
  `dev.tessela.Shell1` com as janelas (`Meta.Window`), os workspaces
  (`Meta.WorkspaceManager`) e os sinais de mudança. Só o provider oficial a chama, de
  fora do sandbox; processos confinados não a alcançam (o filtro já não deixa abrir o
  barramento).
- **Quem chama a extensão.** A interface aceita só o provider: a extensão confere o
  executável de quem chama, como o bridge faz (ADR 0029), e um token do diretório de
  runtime do Tessela, como o broker. Fora disso, qualquer processo do usuário
  enumeraria as janelas da sessão.
- **Sem backend**, o provider existe e diz `unsupported` no `status`, como na ADR 0029.

### Integração com o sistema no GNOME

| função | o que muda |
|---|---|
| notificações | O gnome-shell é dono de `org.freedesktop.Notifications`; o bridge fica em `taken`, como a ADR 0029 prevê. `post` de um app Tessela vai ao GNOME como cliente desse nome. `list` e `notifications.manage` dizem `unsupported`: ler as notificações dos outros exigiria a extensão, e fica fora desta ADR. |
| bandeja | Sem a extensão AppIndicator, ninguém é watcher e o bridge assume, como hoje. Com ela, o bridge se registra como host. |
| mídia, energia, rede, segredos | Os backends Linux de hoje, sem mudança. |
| atalhos globais | O portal GlobalShortcuts, padrão, em vez de algo da extensão. A versão do GNOME que o oferece completo é do spike. |
| aparência | Esquema de cores e cor de destaque pelo portal (`org.freedesktop.appearance`), que a adwaita-shell já espera. |

### Confinamento com `WAYLAND_SOCKET`

A shell iniciada pela extensão recebe o compositor por um descritor herdado, não por um
caminho. Isso é melhor para o confinamento (nada a liberar no Landlock para o socket do
compositor), mas três lugares supõem `WAYLAND_DISPLAY`:

- o runner recusa partir sem `WAYLAND_DISPLAY` nem `DISPLAY` (`apps/tessela/src/lib.rs`);
- o confinamento libera o socket pelo caminho de `WAYLAND_DISPLAY`
  (`apps/tessela/src/confine.rs`);
- o broker mantém um Settings por `WAYLAND_DISPLAY` de quem pergunta
  (`apps/tessela/src/broker.rs`).

`WAYLAND_SOCKET` passa a contar como tela. A shell continua a declarar ao broker o
`WAYLAND_DISPLAY` da sessão, que a extensão lhe passa, para que o Settings abra onde o
usuário está.

O GPUI conecta ao Wayland duas vezes: a sondagem da GPU (`detect_compositor_gpu`) e a
conexão principal, as duas com `connect_to_env`
(`vendor/gpui-linux-gpui-unofficial/src/linux/wayland/client.rs`). `WAYLAND_SOCKET` só
serve uma conexão. Se a sondagem vier antes, a principal falha. A saída provável é uma
correção local em `vendor/`, que a sondagem pule quando houver `WAYLAND_SOCKET`.

### Teste sem tela

`--nested` ganha um segundo compositor: o gnome-shell num `dbus-run-session`, com um
dconf próprio em que a extensão está instalada e ligada. Sem tela, `--headless
--virtual-monitor WxH`, para o `check.sh`. Com tela, `--devkit` (pacote
`mutter-devkit`), que substituiu o `--nested` do gnome-shell no 49. O sway continua:
ele pega erros de protocolo, e o GNOME pega os da extensão.

No Wayland, o Shell não recarrega o JavaScript de uma extensão: mudar a extensão pede
sair da sessão. Por isso o gnome-shell aninhado é o caminho de desenvolvimento dela, não
só de teste.

### Versões

O alvo é o GNOME da versão estável mais recente e a anterior (hoje 51 e 50; o Fedora 45 traz o 51, o Ubuntu 26.04 o 50). A
extensão declara essas em `shell-version` e não tenta cobrir mais: a API do Shell muda
a cada versão.

## Validação

Na ordem, cada passo decide se o seguinte faz sentido:

1. **Spike, numa sessão GNOME 51 real.**
   - O Mutter alvo oferece `zwlr_layer_shell_v1`? Se sim, a seção de superfícies muda.
   - Uma extensão mínima inicia `tessela run` com `Meta.WaylandClient`, e o GPUI abre a
     janela por `WAYLAND_SOCKET` (com ou sem a correção na sondagem da GPU).
   - A extensão posiciona essa janela, a mantém acima em todos os workspaces, a tira
     do alt-tab e reserva espaço para ela. Reservar espaço para a janela de um cliente
     é o maior risco: se não houver API, a barra fica por cima das janelas
     maximizadas, e esta ADR precisa de outra resposta (por exemplo, o renderer St só
     para a barra).
2. **adwaita-shell no GNOME:** barra, gaveta e launcher, com o dismiss vindo da
   extensão.
3. **`provider:windows`** com os dois backends, e o farol listando janelas no GNOME e
   no Hyprland pelo mesmo código.
4. **`--nested` com gnome-shell** no `check.sh`.

O spike precisa de uma máquina com GNOME. Do Mac, só se confere o tipo do código
`cfg(linux)`, como nas ADRs 0029 e 0030.

## Consequências

- O Tessela passa a entregar código JavaScript que roda dentro do compositor, com
  acesso total à sessão. Ele é pequeno e não executa nada de app, mas é mais uma peça
  confiável, revisada como o broker.
- A extensão precisa ser instalada e ligada pelo usuário (ou pelo pacote). Sem ela, no
  GNOME, apps com `Window` rodam e uma shell com `Surface`s não.
- O provider de janelas entra antes do resto do catálogo da fase 2c.
- Uma extensão por versão do GNOME: cada lançamento pede conferir e, às vezes, mudar.

## Em aberto

- **O canal entre a shell e a extensão** para dizer o que cada janela é: título, D-Bus
  ou os dois.
- **Popups com posição relativa** a um nó da barra, que hoje o layer-shell resolve com
  margens: a extensão precisa da mesma conta, com a escala da tela.
- **Várias telas:** em qual monitor cada superfície abre, e o que fazer quando um
  monitor sai.
- **Ler as notificações dos outros apps** pela extensão, para `notifications.manage`.
- **Distribuição:** só pelos pacotes do Tessela que instalam no sistema, como o do Nix
  ou a imagem Bazzite. O Flatpak não instala extensões do Shell. O extensions.gnome.org
  recusa, desde dezembro de 2025, extensões escritas por IA, além de binários junto e
  código minificado: publicar ali pediria a extensão escrita à mão.
- **KDE:** o KWin tem layer-shell, então não precisa desta extensão; um backend de
  janelas para ele seguiria o mesmo contrato.
