# 0028 — `provider:secrets`: o cofre do sistema, com dono por app

Estado: aceita. Implementada em `apps/tessela/src/vault.rs` e em
`providers/secrets.rs`, com o índice no broker e a aba "Segredos" do Settings.

- **Testes:** usam um cofre em memória. Nenhum item foi escrito no chaveiro de
  login, e nenhuma elevação de verdade foi executada.
- **macOS (Keychain):** o código compila e roda, mas não foi usado contra o
  chaveiro real.
- **Linux (Secret Service):** o código compila, mas não foi verificado: a
  máquina de teste estava fora do ar.

Complementa as ADRs [0024](0024-ecossistema-broker-e-confinamento.md) e
[0027](0027-apps-externos.md).

## Contexto

Um app que fala com um servidor guarda uma senha ou um token. Hoje, cada app
resolve isso sozinho:

- num arquivo de configuração, em texto claro;
- ou indo direto ao cofre do sistema, cada um com seu código, sem nada que diga
  ao usuário quem guardou o quê.

O Fuchico, por exemplo, precisa da senha do CalDAV. O `provider:calendar`
também precisa dela.

O sistema já tem um cofre: o Keychain no macOS, e o Secret Service no Linux
(gnome-keyring, KWallet, KeePassXC). O Tessela usa esse cofre, mas não pode
simplesmente repassá-lo aos apps.

**No macOS, a ACL de um item do Keychain é por binário.** O item lembra qual
executável o criou e deixa esse executável lê-lo sem perguntar. Todos os
providers rodam no binário do `tessela`. Para o Keychain, portanto, todo app
que passa pelo provider é o mesmo programa: o segredo do app A estaria aberto
ao app B sem nenhuma pergunta.

**O Secret Service nem tem ACL.** Qualquer processo da sessão lê qualquer item
destrancado.

Logo, quem lê qual segredo é decisão do Tessela, numa camada própria acima do
cofre.

## Decisão

### O cofre é o do sistema, e não há outro

| Sistema | Cofre | Item |
|---|---|---|
| macOS | Keychain de login (`security-framework`) | senha genérica: serviço `tessela:<app>`, conta `<nome>` |
| Linux | Secret Service, coleção padrão (`secret-service`, sessão cifrada por Diffie-Hellman) | atributos `application=tessela`, `tessela-app=<app>` e `tessela-name=<nome>`; rótulo `Tessela: <app>/<nome>` |

**Sem cofre, o provider recusa.** O erro começa com `no-vault:` e diz o
motivo:

- nenhum Secret Service no barramento da sessão;
- o Keychain indisponível, ou que não pode ser destrancado sem alguém ali.

Não há arquivo de reserva, nem cifrado. Um segredo em texto claro num disco é o
que o app faria sozinho, e o Tessela não deve ser o lugar onde isso acontece em
silêncio. O app que recebe `no-vault` decide o que fazer, como faria sem o
Tessela ([0027](0027-apps-externos.md): "se não existe, faça à mão").

### Todo segredo tem dono

O dono é o app que o guardou, o `TESSELA_APP` com que o provider roda: o do
runner, ou o da sessão de um app nativo. O pedido não escolhe o dono.

| Método | Argumentos | Resposta | Pergunta |
|---|---|---|---|
| `get` | `name`, `owner?` | o valor (UTF-8) ou `null` | só se `owner` for outro app: `secrets.other` |
| `set` | `name`, `value` (até 64 KiB) | — | nenhuma: só no próprio app |
| `delete` | `name` | se havia | nenhuma: só no próprio app |
| `elevate` | `argv`, `why` | `{code, stdout, stderr}` | `secrets.elevate`, toda vez |

- **Os nomes são chaves, não caminhos.** Valem letras, dígitos e `. _ - / @`,
  até 128 caracteres, sem parte vazia, `.` ou `..`. O nome do dono segue a
  regra dos ids de app.
- **O próprio app nunca é perguntado.** Ler, gravar e apagar os próprios
  segredos não passa pelo broker.
- **Escrever e apagar valem só no próprio app.** Não existe `set` com `owner`.

### O segredo de outro app

`get` com o `owner` de outro app pede a permissão `secrets.other` ("Ler um
segredo de outro app"), com escopo `<dono>/<nome>`. O prompt mostra quem pede
e de quem é o segredo. "Sempre" vale só para aquele segredo.

- **Mesmo um app confiável é perguntado.** Ler o segredo de outro passa por
  cima da separação que justifica esta camada. Um app confiável não ganha isso
  sem que alguém diga sim.
- **Um app confinado nunca chega a ser perguntado.** O broker recusa antes do
  prompt (`confined: its own only`). Isso vale também para um app que não está
  instalado, já que sem manifesto não há como saber que não é confinado.
  `provider:secrets` entra em `CONFINED_MAY_ASK`: o confinado declara o
  provider para guardar os próprios segredos, e só esses.

Quando Settings esquece um segredo, as concessões `secrets.other` daquele
`<dono>/<nome>` somem com ele. Um segredo novo com o mesmo nome não herda o
"sempre" de outro.

### O índice: nome, dono e uso, nunca o valor

O broker mantém uma tabela `secrets(owner, name, created, used, used_by)`. O
provider avisa por três operações:

- `secret-saved`;
- `secret-used`, com quem leu;
- `secret-forgotten`.

O broker nunca recebe o valor, e o índice não é a fonte da verdade. Um item
que alguém apague pelo Keychain Access fica no índice até que Settings o
esqueça.

Settings ganha a aba **Segredos**. Cada linha mostra:

- `<dono> · <nome>`;
- "usado <data> por <app>" ou "guardado <data>, nunca usado";
- "app não instalado", quando for o caso;
- um botão **Esquecer**.

Esquecer apaga o item do cofre e a linha do índice, e revoga as concessões
daquele segredo (`forgetSecret` em `provider:permissions`). Só um app do
sistema chega a esse método.

### Elevação de privilégio: o sistema pede a senha

Às vezes um app precisa de um comando como administrador, por exemplo para
instalar um serviço do sistema. O Tessela não recebe a senha e não se torna
agente do polkit (isso fica fora do escopo). O papel dele é outro:

1. **Perguntar antes, com o comando exato.** `elevate` pede `secrets.elevate`
   ("Executar um comando como administrador"). O escopo é o `argv` citado
   como num shell, e `why` (até 200 caracteres) vai junto.
   - O programa precisa de um caminho absoluto. O `argv` tem até 64 partes,
     sem NUL.
   - **Esta permissão é perguntada toda vez:** não há "sempre", nem para um app
     confiável. Um "sempre" que alguém dê vira "desta vez", e um "não" não fica
     guardado.
   - O prompt troca os botões por "Negar" e "Permitir desta vez", e avisa que
     a senha será pedida numa janela do próprio sistema.
2. **Entregar o comando ao sistema:**
   - **Linux:** `pkexec <argv>`. O agente de autenticação do polkit da sessão
     pede a senha.
   - **macOS:** `osascript -e 'do shell script "<argv citado>" with
     administrator privileges'`. A janela é a do Authorization Services, a
     mesma de qualquer instalador. Não é uma chamada direta à API (a
     `AuthorizationExecuteWithPrivileges` está obsoleta), mas é o sistema que
     autentica.
3. **Deixar rastro.** A pergunta e a resposta entram no rastro, como qualquer
   outra. O resultado também entra, pela operação `happened`:
   - "elevated";
   - "elevated, exit N";
   - "not elevated: …", quando o sistema negou ou o usuário cancelou.

   A aba Atividade do Settings mostra esse rastro.

A permissão mora em `provider:secrets` porque é a mesma pergunta de fundo:
algo do usuário que não deve sair do app sem ele saber.

### D-Bus no Linux, sockets no Tessela

Os providers usam o D-Bus do sistema (aqui, o Secret Service; o polkit, por
`pkexec`). O protocolo do próprio Tessela continua em sockets Unix com JSON
por linha ([0027](0027-apps-externos.md#no-linux-d-bus-por-baixo-o-protocolo-do-tessela-em-sockets)).

## O que isto não protege

- **Processos fora de um sandbox.** Um processo confiável do usuário pode ir
  direto ao cofre: no Linux, a qualquer item destrancado; no macOS, aos itens
  criados pelo binário do `tessela`, se ele próprio o executar. A camada do
  Tessela separa os apps que passam por ela. Quem a contorna não é impedido,
  como a [0024](0024-ecossistema-broker-e-confinamento.md) já dizia do
  broker.
- **Quem lê pode copiar.** O valor sai do provider em claro, para o app que o
  pediu. "Esquecer" apaga o item do cofre, não o que o app já leu.
- **O índice pode atrasar.** Um item apagado por fora continua listado. Ele não
  dá acesso a nada: é um nome sem valor.

## Consequências

- Um app guarda um token com `secrets.set` e o lê de volta sem perguntas, e o
  usuário vê em Settings o que cada app guardou.
- O `provider:calendar` guarda a senha do CalDAV como segredo do app que
  configurou a conta.
- O broker ganha três tipos de permissão:
  - perguntada mesmo a um app confiável (`secrets.other`);
  - perguntada toda vez (`secrets.elevate`);
  - recusada a um confinado antes de qualquer prompt.
- O Windows continua fora: não há Tessela lá.
