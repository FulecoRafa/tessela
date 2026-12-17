# 0033 — Uma linguagem estilo Kotlin compilada para JS (QuickJS)

Estado: proposta. Fase 1 implementada (crate `tessela-lang`); ver
[Fase 1: o que foi feito](#fase-1-o-que-foi-feito).

Complementa as ADRs [0002](0002-reatividade-no-host.md),
[0010](0010-vocabulario-com-schemas.md), [0015](0015-projetos.md) e
[0032](0032-luau-imports-blocos-e-tipos.md).

## Contexto
A interface é escrita em TSX ou Luau. Nenhum dos dois é o que se quer para
descrever árvores de componentes:
- o TSX mistura marcação XML com código, e código dentro de atributos JSX é
  desconfortável;
- o Luau (com os blocos da ADR 0032) chega perto, mas a reatividade continua
  manual (`function() return … end` em toda prop que muda), e erros de
  props só aparecem na execução.

O que se quer é o estilo de Kotlin e Compose:
`Column(gap = 4) { Text("…") }`, com `if` e `for` dentro do bloco, sem
marcar à mão o que é reativo, e com o compilador apontando props erradas.
Também se quer usar as APIs do sistema (módulos e serviços) de forma tipada
e interativa, como no PowerShell, sem escrever uma CLI para cada uma.

Restrições: manter o que já existe e funciona.
- o sandbox, os limites de CPU e memória e o hot reload;
- signals e props-função, com a reatividade no host (ADR 0002);
- os imports confinados (ADR 0015);
- os widgets e o `@kit` existentes, que são TSX.

## Decisão
**Uma linguagem nova, compilada para JavaScript e executada pelo QuickJS.**
Não há VM nova. O compilador é mais uma etapa do engine QuickJS, como o oxc
já é para o TSX.

```text
arquivo .tes ─► compilador (Rust, no host) ─► módulo ES ─► QuickJS (sandbox)
                lexer → parser → checagem      + mapa de linhas      │
                → geração de texto JS                               ▼
                                          árvore de nós ($bind/$fn) ─► tessela-view ─► GPUI
```

O nome e a extensão (`.tes`) são provisórios.

### Por que JS e não Luau
- **Interoperar com o TSX.** Cada entrada roda num engine só, e um engine não
  importa arquivos de outro. Gerando JS, a linguagem importa componentes do
  `@kit` e o TSX importa os dela; nada precisa ser reescrito.
- **O gerador é pequeno.** O JS sai como texto, direto da AST da linguagem,
  com o mapa de linhas no formato que o `log` do QuickJS já usa. A ideia
  inicial era montar a AST do oxc e usar o codegen dele; na fase 1 o texto
  direto se mostrou mais simples e não puxa o oxc para o compilador.
- **`async`/`await` nativo** para chamar módulos e serviços.
- Biblioteca padrão maior (strings, regex, `Map`/`Set`, datas).

O Luau continua suportado (ADR 0032) e é mais leve por instância. O custo do
engine é pequeno perto do da UI: no bench, o runtime do widget gasta 0,5 % da
CPU a 100 Hz.

### Etapas
1. **Carregamento.** O `QuickJs` passa a aceitar `.tes`. O `ProjectLoader`
   escolhe a etapa pela extensão: `.tes` passa pelo compilador e `.tsx`/`.ts`
   pelo oxc. Os dois podem se importar. A leitura continua pelo `Sources`, então
   o confinamento e o hot reload não mudam.
2. **Parser** escrito à mão (descida recursiva e Pratt), para dar erros com
   linha e coluna do arquivo original.
3. **Checagem.** Usa os schemas do vocabulário (ADR 0010), os mesmos que
   validam a árvore na execução:
   - componente desconhecido;
   - prop desconhecida ou obrigatória faltando;
   - literal fora de um enum;
   - filhos dados a um componente que não aceita filhos.
4. **Geração** de JS com as mesmas chamadas `__jsx` que o TSX transpilado usa,
   mais o mapa de linhas.
5. **Execução** sem mudança: props-função viram `$bind`, `on*` viram `$fn`,
   e o host materializa e desenha.

### A linguagem
É um subconjunto de Kotlin, só o que serve à UI e à automação:
- `val`/`var`;
- `fun`;
- lambdas `{ x -> … }` e lambda final;
- argumentos nomeados;
- templates `"$x ${expr}"`;
- `if` e `when` como expressões, `for`;
- `?.` e `?:`;
- `import … from "./x"` / `"@kit/x"`.

Classes ficam fora no começo.

**Chamada de componente.** `Nome(args) { bloco }`.
- O primeiro argumento posicional preenche o shorthand do schema:
  `Text("oi")`, `Button("Mais")`.
- Os demais argumentos são nomeados.
- Handlers são sempre nomeados: `onClick = { … }`.
- O bloco final só é aceito por componentes que aceitam filhos. Nos outros, é
  erro de compilação, não um handler implícito.

**Blocos.** Num bloco, cada expressão que é um componente vira um filho. O
compilador monta a lista de filhos em tempo de compilação. Não há o coletor em
runtime que o Luau precisa (ADR 0032).

**Reatividade inferida**, como as runes do Svelte 5:
- `var x = state(v)` declara um signal. Ler `x` vira `x()`; `x = v` e
  `x += 1` viram `set`/`update`.
- `val y = derived { … }` vira `memo`.
- Uma expressão numa prop que lê um signal vira binding (`() => …`). Uma que
  não lê fica como valor.
- Num bloco, cada `if`, `when` ou `for` que lê um signal vira um binding
  próprio. O bloco roda uma vez, e só o trecho afetado roda de novo.
- Dentro de handlers não há rastreamento: leituras usam `peek`.
- `untrack { … }` é a saída explícita.

**Exemplo.** Fonte:

```kotlin
import Card from "@kit/card"

var count = state(0)
val items = state(listOf("a", "b"))

export default Column(gap = 4) {
    Text("Cliques: $count")
    Button("Mais", onClick = { count += 1 })
    if (count > 3) Text("muito!", tone = "warning")
    for (item in items) Card(key = item, title = item)
}
```

JS gerado:

```js
import Card from "@kit/card";
const count = signal(0);
const items = signal(["a", "b"]);
export default __jsx(Column, { gap: 4 },
  __jsx(Text, { text: () => `Cliques: ${count()}` }),
  __jsx(Button, { label: "Mais", onClick: (it) => {
    count.update((__x) => __x + (1));
  } }),
  () => ((count() > 3) ? __jsx(Text, { text: "muito!", tone: "warning" }) : null),
  () => Array.from(items() ?? [], (item) => __jsx(Card, { key: item, title: item })));
```

É a saída real do compilador (teste `adr_example` em `tessela-lang`).

**Tipos.** São graduais. A primeira fase checa:
- componentes e props, pelos schemas;
- funções dos módulos, por declarações;
- tipos locais simples, por inferência.

O que vem do TSX ou não tem declaração é dinâmico. Tipos completos ficam para
depois.

**APIs do sistema.** Os módulos continuam sendo a única porta, com as mesmas
capacidades no manifesto.
- O compilador recebe as declarações de cada módulo e recusa, na compilação,
  uma chamada a um módulo que o manifesto não pede.
- Mais tarde, as declarações dos serviços podem vir da operação `describe` do
  protocolo.
- `await` exige que o engine QuickJS execute as tarefas pendentes de Promises,
  o que ele não faz hoje. Isso é trabalho desta ADR.

**Quando compila.** Ao carregar, no host, como o TSX, com cache pelo hash do
conteúdo. O mesmo compilador, como biblioteca, serve a:
- `tessela check`;
- um servidor de linguagem (diagnósticos e autocompletar a partir dos schemas);
- o REPL.

**REPL** (`tessela repl`), no modelo das *submissões* do C# Interactive:
- cada linha é compilada contra os símbolos das anteriores;
- cada linha roda numa instância QuickJS que continua viva, com o mesmo sandbox;
- o autocompletar vem do compilador: componentes, props, variáveis da sessão e
  funções dos módulos.

Há dois modos:
- **avulso**, com capacidades concedidas na linha de comando;
- **conectado a um app em execução** pelo socket de controle, para ler signals
  e chamar serviços ao vivo.

Uma expressão que devolve um componente pode aparecer no devtools (ADRs 0018
e 0019).

### Fases
1. Parser, geração de JS e reatividade inferida para o subconjunto acima, com
   testes ponta a ponta no harness de `sandbox.rs`.
2. Checagem pelos schemas e `tessela check`; servidor de linguagem com
   diagnósticos.
3. Módulos tipados, `await` e as tarefas de Promises no engine.
4. REPL.
5. Scripts e serviços derivados em `.tes`, sem UI (ver a seção abaixo).

### Fase 5: scripts e serviços derivados
A linguagem não serve para escrever serviços que tocam o sistema. Um serviço
existe para fazer o que o sandbox não deixa (D-Bus, arquivos, processos, rede,
bibliotecas nativas), e dar isso ao `.tes` exigiria um runtime inteiro no estilo
do Node: uma API de sistema para desenhar e manter, sem o ecossistema de Go,
Python e Rust, num interpretador lento para trabalho pesado, e com autoridade
de sistema do lado do convidado. Esses serviços continuam nos SDKs da
ADR 0022.

Ela serve para **compor** serviços, no mesmo sandbox e com as mesmas
capacidades do manifesto, sem nenhuma API nova de sistema:
- **Scripts e automação.** Uma instância sem UI (o host já tem o renderer
  `Headless`) roda efeitos fora da árvore:
  ```kotlin
  val power = use("power")
  val bat = power.subscribe("battery")
  effect {
      if (bat?.level < 20 && bat?.charging == false)
          power.call("set_profile", mapOf("profile" to "power-saver"))
  }
  ```
- **Serviços derivados.** Um `.tes` sem UI cujos `export val` viram caminhos
  assináveis e cujos `export fun` viram métodos, servidos pelo host no
  protocolo de sempre (`subscribe`, `get`, `call`, `describe`). Um signal
  exportado é exatamente um caminho: `get` é o valor atual, `subscribe` manda
  cada mudança. Quem consome não sabe se o outro lado é Go ou `.tes`.
  ```kotlin
  export val resumo = derived { "${bat?.level}% · ${net?.ssid ?: "offline"}" }
  export fun alternarPerfil() { power.call("cycle_profile") }
  ```
  O nome publicado vem do manifesto, e outro projeto o consome com a
  capacidade `service:<nome>` de sempre.
- **Blocos de escopo** (`use (recurso) { … } else { … }`): adquire na
  entrada, libera na saída por qualquer caminho; o `else` roda quando a
  aquisição falha. Os recursos (`Lockfile`, `Mutex` com nome) são módulos do
  host, cada um com sua capacidade, e o host registra o que cada instância
  tem: libera no fim da chamada ao convidado e quando a instância cai,
  recarrega ou estoura CPU ou memória. O `finally` gerado é conveniência, não
  garantia, porque a interrupção por CPU não deixa o convidado reagir. Até o
  `await` (fase 3) só há tentativa sem espera. Num bloco de UI, `use` liga o
  recurso ao tempo em que o trecho está na árvore.

O que falta para isso: `effect { }` fora de um bloco de UI; o host carregar
uma entrada sem superfície e expor os exports de uma instância como serviço
num socket; e os módulos de recurso. Os módulos tipados e o `await` da fase 3
deixam as chamadas diretas (`power.setProfile(…)`), mas não são pré-requisito.

### Fase 1: o que foi feito
- `crates/tessela-lang`: lexer, parser (descida recursiva, precedência por
  níveis) e gerador de JS em texto, com mapa de linhas. API:
  `compile(fonte, componentes) -> Output { code, lines }`. Os componentes
  (nome e shorthand) vêm do `HostCtx`, então um componente desconhecido já é
  erro de compilação.
- O QuickJS aceita `.tes` como entrada e em imports; `.tes` e `.tsx` se
  importam nos dois sentidos. `tes` entrou em `IMPORT_EXTENSIONS`.
- Erros saem como `arquivo.tes:linha:coluna: mensagem`.
- Regras que a implementação fixou:
  - `state(...)` e `persist(...)` declaram signals com `val` ou `var`; só `var`
    aceita atribuição. `derived { }` exige `val`.
  - Uma `fun` minúscula que lê um signal (direta ou indiretamente) é reativa:
    chamá-la numa prop gera binding.
  - Uma `fun` maiúscula é componente. Os parâmetros viram props que aceitam
    valor ou binding (lidos com `__v`), menos tipos-função, `on*` e
    `children`. Argumentos posicionais seguem a ordem dos parâmetros.
  - Componentes importados só recebem argumentos nomeados: o compilador não
    conhece os parâmetros deles.
  - Num bloco de UI, filho é: chamada de componente, string, nome, número,
    `if`, `when` ou `for`. O resto roda pelo efeito; quando há efeitos, o
    bloco vira uma função executada no lugar que junta os filhos.
  - `==` vira `===` (com `null`, `==`); `?:` vira `??`; `a..b`, `x in c` e
    `a to b` têm helpers locais, incluídos só quando usados.
  - Tipos são lidos e ignorados, menos para saber se um parâmetro é função.
- Testes: unitários no crate e, em `crates/tessela/tests/sandbox.rs`, o mesmo
  contador do Luau e do TSX (só o binding afetado roda de novo), `if`/`for`/
  `when` reativos, componente local com props e filhos, imports cruzados com
  TSX, erros com posição e o limite de CPU.
- Fica para depois: checagem pelos schemas (fase 2), cache da compilação pelo
  hash, `key` em `for`, classes, `try`/`catch`, desestruturação, e mapa de
  colunas (o `log` só usa linhas).

## Alternativas
- **Compilar para Luau.** VM mais leve e código gerado mais simples, mas sem
  interoperar com o TSX que a shell já usa.
- **Svelte.** O compilador já existe em Rust ([rsvelte], para o oxc), mas:
  - o runtime dele espera um DOM;
  - o renderizador customizado ainda não está estável;
  - a sintaxe é template HTML, que é o que se quer evitar.

  Fica a ideia da reatividade inferida.
- **KDL ou outra linguagem de dados.** Ela descreveria a árvore, mas não o
  código. A lógica voltaria para outra linguagem.
- **Uma VM própria.** Perderia o sandbox, os limites e o hot reload já
  resolvidos e verificados.

## Consequências
- Mais uma sintaxe para manter: TSX e Luau continuam. A nova só substitui o TSX
  nos arquivos em que for adotada.
- Uma crate nova para o compilador, `tessela-lang`, sem dependências. A
  checagem da fase 2 vai depender dos schemas do `tessela-view`.
- O QuickJS ganha uma segunda origem de código (`compile_source`): `.tes` vai
  ao compilador, o resto ao oxc. O mapa de linhas e os erros seguem o mesmo
  caminho.
- Ainda abertos: o nome e a extensão; como declarar os tipos dos módulos (um
  arquivo por módulo ou gerado pelo `describe`); se `key` deve ser obrigatório
  em `for`.

[rsvelte]: https://sveltethemes.dev/baseballyama/rsvelte
