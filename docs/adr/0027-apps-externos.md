# 0027 — Apps externos: um binário próprio, o Tessela quando existe

Estado: aceita, implementada no broker, no `tessela open` e no SDK Rust
(`tessela_service::platform`). A identidade pelo par foi testada no macOS
(`LOCAL_PEERPID` e `proc_pidpath`) e, em 2026-12-21, no Linux, numa VM Fedora 44
(`SO_PEERCRED` e `/proc/<pid>/exe`), junto com o escopo do systemd que a
[0035](0035-sidecars-e-catalogo.md#identidade-o-escopo-do-systemd-e-o-flatpak-info)
acrescentou.

Complementa as ADRs [0022](0022-sdk-rust-e-servicos-num-processo.md) e
[0024](0024-ecossistema-broker-e-confinamento.md).

## Contexto

O README abre dizendo o que o Tessela é:

> **Tessela é uma plataforma de apps para a sessão do desktop.** Um broker liga
> apps e providers por intenções, pedindo permissão ao usuário.

Até aqui, todo app dessa plataforma nascia dentro dela: o runner (`tessela run`)
lia um `tessela.toml`, iniciava os plugins e desenhava as superfícies TSX. Um
programa que já existe fora dela não tinha como entrar. É o caso do Fuchico, um
app nativo em GPUI com binário próprio, que roda no Linux, no macOS e no Windows.

Esse programa quer três coisas do Tessela:

- oferecer um widget na barra lateral;
- usar providers oficiais (calendário, segredos);
- pedir permissões pelo mesmo prompt que os outros apps usam.

E não pode depender dele. **O princípio é: se o Tessela existe, use-o; se não
existe, faça à mão.** O Fuchico continua rodando sozinho em todo sistema, com a
própria configuração e o próprio chaveiro.

Falta ao broker, portanto, saber quem é um processo que ele não iniciou. A ADR
0024 diz que, entre processos fora de um sandbox, a identidade vem de
`TESSELA_APP`, definido pelo runner. Um app nativo não passa pelo runner, e
uma variável que o próprio processo define não identifica nada.

## Decisão

### O manifesto de um app nativo

Um app nativo é um app instalado como qualquer outro (`tessela install`), com
um `tessela.toml`. Esse manifesto ganha uma seção `[native]`:

```toml
name = "fuchico"
id = "dev.fuchico"
trust = "trusted"

[native]
binary = "/Applications/Fuchico.app/Contents/MacOS/fuchico"   # ou relativo à pasta do app
args = ["--from-tessela"]                                      # opcional

[surfaces]

[[widgets]]
name = "rotina"
title = "Rotina de hoje"
entry = "widgets/rotina.tsx"
capabilities = ["service:fuchico", "provider:calendar"]

[plugins.fuchico]
command = ["/Applications/Fuchico.app/Contents/MacOS/fuchico", "--service"]
services = ["fuchico"]
```

- **`[native] binary`** é o executável que é este app quando roda sozinho. Um
  caminho relativo é resolvido a partir da pasta do manifesto. Para comparar,
  o broker segue os links do caminho.
- **Os widgets TSX** (`[[widgets]]`) continuam sendo do runner. Um widget do app nativo é um
  widget como outro qualquer, desenhado pelo Tessela, e fala com o app pelos
  serviços que o app declara.
- **`[plugins.<x>] services`** declara esses serviços, escritos com o
  `tessela-service` ([0022](0022-sdk-rust-e-servicos-num-processo.md)). O
  plugin pode ser o próprio binário com outro argumento.

### O app nativo fica no nível confiável

Um app com binário próprio roda fora de qualquer sandbox: o Tessela não o
inicia num Landlock, e no macOS não há sandbox para ele. Pelas regras de
identidade da [0024](0024-ecossistema-broker-e-confinamento.md#níveis-de-confiança),
ele é, portanto, **confiável**.

O manifesto precisa dizer `trust = "trusted"`, e `[native]` com
`trust = "confined"` é recusado ao carregar. Um manifesto que se diz confinado
prometeria um isolamento que ninguém aplica.

Ser confiável não dispensa a aprovação. Como na 0024, um app confiável só tem
seus pedidos tratados como confiáveis depois que alguém aprova, uma vez, aquele
app naquela pasta (a pergunta `trust.run`). Antes disso, o broker pergunta ao
usuário cada permissão, como faria com um confinado. A saudação da sessão diz
em que ponto o app está (`approved`).

### Como o broker reconhece o app

Há duas portas, e as duas terminam no mesmo lugar: uma **sessão**. É uma
conexão com o broker em que todo pedido é do app identificado, diga o pedido o
que disser.

**1. Lançado pelo Tessela: `tessela open <app> [ARGS...]`.**

1. O comando carrega o app instalado e faz a pergunta `trust.run`, se ainda
   não foi feita.
2. Abre uma conexão com o broker e pede `adopt`.
3. O broker só aceita `adopt` de uma conexão cujo par é o próprio binário do
   `tessela`, verificado pelas credenciais do par, como abaixo.
4. O comando se põe num escopo novo do systemd de usuário,
   `app-tessela-<id>-<pid>.scope` (a [0035](0035-sidecars-e-catalogo.md)), e
   espera o systemd confirmar. `<id>` é o `id` do manifesto, ou o nome. Sem
   systemd, ou se ele não responder em 3 s, segue sem escopo.
5. O comando tira o `FD_CLOEXEC` do descritor e faz `exec` do `binary`, com
   `TESSELA_BROKER_FD=<fd>:<pid>`.
6. O pid acompanha o descritor porque `exec` mantém o pid. Um filho do app vê a
   variável, mas não o descritor, e o SDK o ignora.

**2. Iniciado sozinho: `hello`.**

O app conecta em `$XDG_RUNTIME_DIR/tessela/broker.sock` com o token de
`broker.token` e diz `hello`. O broker pergunta ao kernel qual pid conectou e
qual arquivo esse pid executa:

| Sistema | pid do par | executável |
|---|---|---|
| Linux | `SO_PEERCRED` | `/proc/<pid>/exe` |
| macOS | `getsockopt(SOL_LOCAL, LOCAL_PEERPID)` | `proc_pidpath` |

Em seguida, procura entre os apps instalados aquele cujo `[native] binary` é
esse arquivo:

- se nenhum for, recusa;
- se dois disserem que são o mesmo binário, recusa os dois, porque não há como
  saber qual deles chama.

No Linux, antes disso, o broker lê a origem do pid
([0035](0035-sidecars-e-catalogo.md#identidade-o-escopo-do-systemd-e-o-flatpak-info)):

- um processo dentro de um Flatpak nunca é um app nativo, qualquer que seja o
  caminho do executável, que é o do sandbox;
- quando o executável não aponta um app só (nenhum, ou dois com o mesmo
  binário), o escopo `app-tessela-<id>-*.scope` em que o `tessela open` o pôs
  decide: é o app instalado com esse id, entre os que têm o binário, se algum
  tiver. Assim um filho do app com outro executável (um auxiliar do Electron,
  um interpretador) é do app. Só conta o escopo cujo lançador é `tessela`;
- quando o executável aponta um app só, vale o executável, mesmo que o escopo
  diga outro: é o código que roda.

Nenhum campo do pedido entra nessa conta.

O audit token do macOS (`LOCAL_PEERTOKEN`) identificaria o processo sem a
corrida do pid. Ele fica para quando houver um uso que precise dele: o caminho
que o kernel devolve já é o que o manifesto compara.

### O que a sessão faz

Uma linha JSON por pedido, uma resposta por linha:

| Pedido | Resposta |
|---|---|
| (ao conectar) e `{"op":"who"}` | `{app, id, trust, approved, how, services}`. `how` é `launched` ou `peer`. |
| `{"op":"check", provider, method, permission, title, scope}` | `{allow, why}`. O `app` do pedido é ignorado: vale o da sessão. |
| `{"op":"attach","providers":["calendar","secrets"]}` | `{services}`. O broker inicia esses providers oficiais em nome do app. |
| `{"op":"trace"}` | O rastro de permissões só deste app. |

O `attach` inicia `tessela provider <nome>` com `TESSELA_APP` igual ao app da
sessão. Os sockets ficam em `$XDG_RUNTIME_DIR/tessela/<app>/native/`, ao lado
dos do runner (`services/`) e não no meio deles, de modo que o widget e o app
podem estar abertos ao mesmo tempo. Os providers terminam quando a sessão
fecha.

Só os providers oficiais podem ser pedidos, e `permissions` só por um app do
sistema, como numa superfície. Cada provider pergunta as próprias permissões
ao broker, como já faz para os widgets.

### O SDK: `tessela_service::platform`

O lado do app fica no crate que os serviços já usam. É bloqueante e só usa a
std, para que um app em qualquer runtime, ou em nenhum, pergunte uma vez ao
iniciar e siga adiante:

```rust
match tessela_service::platform::detect() {
    Some(mut tessela) => {
        let dir = tessela.attach(&["calendar"])?;
        let mut cal = platform::Client::connect(dir.join("calendar.sock"))?;
        // ...
    }
    None => { /* à mão */ }
}
```

`detect()` procura, nesta ordem:

1. o descritor herdado;
2. o broker no socket;
3. o comando `tessela` no `PATH`, para iniciar o broker como o próprio comando
   faria.

Sem nenhum deles, devolve `None`, e `connect()` diz o motivo. `Client` é um
cliente bloqueante de um socket de serviço (`call`, `get`).

### No Linux, D-Bus por baixo; o protocolo do Tessela, em sockets

Os providers oficiais usam o D-Bus do sistema quando precisam dele (Secret
Service, por exemplo). O protocolo do próprio Tessela, entre apps, broker e
providers, continua em sockets Unix com JSON por linha. Um app nativo não
precisa falar D-Bus para usar o Tessela.

## O que isto não protege

**As credenciais do par não são uma fronteira entre processos do mesmo usuário
fora de um sandbox.**

- O pid é o de quem chamou `connect`. Um processo que conecta e passa o socket
  a um filho, ou que faz `exec` de outro binário, continua com a conexão.
- Um processo qualquer do usuário pode executar o binário do Fuchico com um
  argumento seu e falar por ele.
- Um processo qualquer do usuário pode criar um escopo `app-tessela-<id>-*`
  (`systemd-run --user --scope`) e entrar nele.

O broker sabe com que app instalado está falando, e o rastro diz isso. Não
impede que um processo confiável se passe por outro. A 0024 já dizia o mesmo
do token e de `TESSELA_APP`. Apps confinados continuam separados pelo
confinamento, não por isto.

No macOS, os itens do Keychain têm ACL por binário, e todos os providers rodam
no binário do `tessela`. A separação entre os segredos de um app e os de outro
é, por isso, do próprio Tessela ([0028](0028-provider-secrets.md)).

## Consequências

- Um app nativo entra no Tessela sem deixar de ser o que é. O caminho sem
  Tessela continua sendo o padrão, e o Fuchico só compila a integração com a
  feature `tessela`.
- O broker passa a guardar conexões abertas por app (sessões) e a iniciar
  providers fora do runner. Eles terminam com a sessão.
- `tessela open` é a forma recomendada de lançar o app a partir do Tessela
  (lançador, intents). `hello` cobre o app aberto pelo Finder, pelo Dock ou
  pelo menu do sistema.
- No Windows não há Tessela, e o SDK (sockets Unix) não compila lá. O app
  compila a integração só em Unix (`cfg(unix)`) e, no Windows, faz tudo à mão.
