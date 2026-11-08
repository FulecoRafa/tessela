# 0029 — `provider:calendar`: CalDAV com cache local, e o `tessela-caldav`

Estado: aceita. Implementada em `crates/tessela-caldav` (o cliente, sem UI) e
em `apps/tessela/src/providers/calendar.rs` (o provider).

- **Testes:** o provider é testado contra um servidor falso, um cofre em
  memória e um broker falso. O cliente é testado contra um servidor HTTP
  local (`wiremock`).
- **Servidor de verdade:** a ligação entre o provider e o cliente
  (`Dav` em `calendar.rs`) compila, mas não foi usada contra um servidor
  CalDAV real (Nextcloud, Radicale, iCloud, Fastmail).
- **Linux:** não verificado. A máquina de teste estava fora do ar.

Complementa as ADRs [0024](0024-ecossistema-broker-e-confinamento.md),
[0027](0027-apps-externos.md) e [0028](0028-provider-secrets.md).

## Contexto

O Fuchico sincroniza tarefas com um servidor CalDAV (VTODO), num módulo
próprio dentro do `fuchico-core`. Outros apps querem o calendário também, por
exemplo um widget da barra lateral com os eventos do dia. Sem o Tessela, cada
um teria de:

- refazer a descoberta do servidor e as consultas;
- guardar a senha do CalDAV, cada um a sua cópia;
- buscar no servidor a cada vez que mostra o dia.

## Decisão

### Um crate sem UI: `tessela-caldav`

O CalDAV do Fuchico sai do `fuchico-core` para `crates/tessela-caldav`, sem
nada de UI e sem o `keyring`:

- `client`: descoberta (`current-user-principal`, `calendar-home-set`),
  listagem de calendários, `REPORT`, `PUT` com `If-Match` / `If-None-Match` e
  `DELETE`;
- `ical` (VTODO) e, novo, `events` (VEVENT);
- `sync`, `matcher` e `sidecar`: as tarefas em markdown contra as VTODO, como
  no Fuchico (o arquivo continua `.fuchico-sync.json`);
- `config`: contas e pastas ligadas. A senha passa pelo trait
  `Credentials`, que cada um implementa: o Fuchico pelo `keyring`, o Tessela
  pelo cofre da [0028](0028-provider-secrets.md).

O Fuchico pode depender do crate no lugar da sua cópia. Essa troca fica para
depois: por enquanto, o backend local do Fuchico continua com o módulo dele.

**Eventos recorrentes vêm expandidos pelo servidor.** A consulta de um
intervalo pede `<C:expand>`, e o servidor devolve cada ocorrência com seu
`RECURRENCE-ID`. O cliente nunca avalia uma `RRULE`.

**Uma ocorrência é só leitura.** Gravá-la de volta trocaria a série inteira
por aquela instância. Mudar uma ocorrência é coisa de um app de calendário,
não deste provider.

### O provider

| Método / tópico | Argumentos | Resposta | Pergunta |
|---|---|---|---|
| tópico `events` | — | `{from, to, events, accounts, error}` | `calendar.read`, ao iniciar |
| `range` | `from?`, `to?` (sem eles: hoje) | — | `calendar.read` |
| `events` | `from`, `to` | os eventos do cache | `calendar.read` |
| `create` | `calendar`, `summary`, `start`, `end?`, `allDay?`, `location?`, `description?` | `{id}` | `calendar.write`, escopo o calendário |
| `update` | `id` e os campos de `create` | `{id}` | `calendar.write`, escopo o calendário |
| `addAccount` | `server`, `username`, `password`, `label?` | `{id, calendars}` | `calendar.account`, escopo o servidor |
| `removeAccount` | `id` | se havia | nenhuma: só o app que a conectou |

Detalhes:

- **Tópicos não têm parâmetros.** Por isso o intervalo do tópico `events` é
  do provider (um por app): hoje, no fuso da máquina, até alguém chamar
  `range`. "Hoje" vira à meia-noite. `events` responde uma consulta avulsa
  sem mudar o tópico.
- **Os horários** entram em RFC 3339, em `YYYY-MM-DDTHH:MM` local ou como uma
  data (o começo daquele dia local). Saem em RFC 3339 com o fuso da máquina,
  então um widget lê `09:00` com `start.slice(11, 16)`. Um intervalo vai até
  366 dias.
- **Um evento de dia inteiro é o dia desta máquina.** O dia 8 vai da
  meia-noite local do dia 8 à do dia 9, qualquer que seja o fuso em que o
  servidor o escreveu. Sem isso, em São Paulo, o feriado de amanhã apareceria
  hoje a partir das 21h.
- **O `id` de um evento** é a URL do recurso, e a de uma ocorrência leva
  `#<RECURRENCE-ID>`. `update` recusa uma ocorrência (`occurrence:`) antes de
  perguntar qualquer coisa.
- **`update` grava contra a versão que o cache viu** (`If-Match` com o etag).
  Se outro mudou o evento antes, o erro começa com `changed:`. Um servidor
  que não mandou etag recebe `If-Match: *`: o recurso tem de existir, mas
  não há guarda de concorrência.
- **`create`** escolhe um UID novo e grava em `<calendário>/<uid>.ics` com
  `If-None-Match: *`: nunca substitui o que existe.

### As permissões

| Permissão | Título | Escopo |
|---|---|---|
| `calendar.read` | Ver seu calendário | `all`: todos os calendários |
| `calendar.write` | Criar e alterar eventos | a URL do calendário |
| `calendar.account` | Conectar uma conta de calendário | o servidor |

São as perguntas de sempre do broker ([0024](0024-ecossistema-broker-e-confinamento.md)):
um app confiável passa sem prompt, e um "sempre" fica guardado. Até
`calendar.read` ser permitido, o tópico fica vazio, com o erro em `error`. Um
`range` pergunta de novo.

**Um app confinado não declara `provider:calendar`.** O provider vai à rede
por ele. Com `addAccount` e `create`, um app sem rede escolheria um servidor
e mandaria dados para lá. Por isso `provider:calendar` não está em
`CONFINED_MAY_ASK`.

### A senha é um segredo do app que conectou a conta

`addAccount` lista os calendários da conta antes de guardar qualquer coisa,
e isso confere a senha. Depois:

- a senha vai para o cofre como segredo do app que pediu, com o nome
  `caldav/<id da conta>`, e o índice do broker ouve `secret-saved`. A
  aba Segredos do Settings lista esse segredo, sem o valor, como qualquer
  outro;
- a conta vai para o cache sem senha: dono, rótulo, servidor e usuário.

O servidor tem de ser `https://`, ou `http://` só nesta máquina (`localhost`,
`127.0.0.1`, `[::1]`). Do contrário a senha iria em claro pela rede.

Quando outro app lê o calendário, o provider lê a senha do cofre do dono, e
o índice ouve `secret-used` com quem leu (`by`). **A senha não sai do
provider:** quem pediu recebe eventos, não a senha. Por isso não há
`secrets.other` aqui. A pergunta é `calendar.read`, sobre os eventos.

`removeAccount` vale só para o app que conectou a conta. Ele apaga o segredo
(`secret-forgotten`), a conta, os calendários e os eventos do cache. Esquecer
o segredo pelo Settings deixa a conta no cache sem senha. A sincronização
dela passa a dizer `no-password:` até alguém conectar de novo.

### O cache

O cache é um SQLite em `$XDG_STATE_HOME/tessela/calendar.db`, em modo WAL. É
um só para todos os apps, e o servidor continua sendo a verdade. Ele guarda:

- as contas (sem senha);
- os calendários de cada conta;
- os eventos, com href e etag.

A sincronização busca o intervalo atual de cada calendário a cada 5 minutos,
e logo depois de `range`, `addAccount`, `create` ou `update`. O que o
servidor mandou para o intervalo **substitui** o que o cache tinha nele: um
evento apagado lá some daqui. O tópico mostra primeiro o cache e depois o
resultado da sincronização.

**Um servidor fora do ar não apaga nada.** A conta guarda o erro (`error`) e
a hora da última sincronização que deu certo (`synced`). Os eventos já
buscados continuam no tópico.

Os calendários de uma conta são listados de novo uma vez por processo. Um
calendário que sumiu do servidor some do cache com seus eventos.

### D-Bus no Linux, sockets no Tessela

O CalDAV é HTTP. Nada aqui passa pelo D-Bus. O `reqwest` precisa do tokio,
que o resto do Tessela não roda (é `smol`/`async-io`), então o provider tem um
runtime próprio, com um worker.

## O que isto não faz

- **Apagar eventos.** O cliente tem `DELETE`, mas o provider não o expõe
  ainda.
- **Mudar uma ocorrência**, ou uma série a partir de uma ocorrência.
- **Tarefas (VTODO) pelo provider.** As tarefas do Fuchico continuam no
  Fuchico. O crate tem o código, mas o provider só fala de eventos.
- **Convites, participantes e alarmes.** O evento tem só título, horário,
  local e descrição. `update` grava esses campos: outros campos que o evento
  tinha no servidor (participantes, alarmes) se perdem.
- **Fusos no evento criado.** `create` grava em UTC, ou como data para um
  evento de dia inteiro. Um app de calendário mostra o horário certo, mas sem
  o `TZID` de origem.

## Consequências

- Um widget mostra o dia com `provider("calendar").subscribe("events")`, sem
  servidor nem senha.
- O Fuchico, com a feature `tessela`, pode usar este provider como backend de
  calendário, e o `provider:secrets` para a senha.
- O cache é compartilhado: o que um app buscou, outro mostra sem ir ao
  servidor. Ainda assim, cada app só vê depois de `calendar.read`.
