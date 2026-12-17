# 0032 — Luau: imports, `when`/`each`, blocos e tipos gerados

## Contexto
O Luau tinha o mesmo sandbox e a mesma reatividade do TSX, mas não importava
arquivos: um projeto em Luau não podia ter mais de um arquivo nem usar o
`@kit`. Por isso a `adwaita-shell` é toda em TSX. Faltavam também
condicionais e listas que não fossem `cond and Node{}` e laços montando
tabelas à mão, e os tipos do editor (`widgets/marathon.d.luau`) eram escritos
à mão e já não listavam os primitivos estilizados nem os componentes ricos.

## Decisão
**`require`** importa arquivos do projeto do mesmo jeito que o TSX
(ADR 0015): só `./x`, `../x` e `@pacote/x`, resolvidos por
`tessela_core::resolve_import` e lidos pelo host (`Sources`), o que mantém o
confinamento à raiz e o hot reload dos arquivos importados. O caminho tenta
`x` (se já termina em `.luau`/`.lua`), `x.luau`, `x.lua`, `x/init.luau` e
`x/init.lua`. Cada arquivo roda uma vez por instância; chamadas seguintes
devolvem o mesmo valor; um ciclo é erro. Os módulos compartilham as globais
da extensão. A leitura conta como tempo do host (`rearm`), como no QuickJS.
Sem `Sources`, `require` existe e recusa com uma mensagem clara.

O nome é `require`, e a sintaxe `@alias/x` é a do *require-by-string* do
Luau, para o luau-lsp entender os imports. Uma diferença: em `init.luau`,
`./x` é relativo ao próprio arquivo (como no TSX), não à pasta-mãe.

**`when(cond, sim, nao?)`** e **`each(lista, fn)`** no prelúdio. Se `cond` ou
`lista` é um signal ou uma função, o resultado é um binding e acompanha as
mudanças; senão é avaliado uma vez. `each` devolve uma lista de filhos, que o
host já achata.

**Blocos**: uma função passada como filho é um bloco. Os componentes
construídos enquanto ele roda, e não passados a outro componente, viram seus
filhos, como num builder de Kotlin ou Compose:

```lua
Column { gap = 4, function()
	Text "título"
	if aberto() then Text "detalhes" end
	each(itens, function(i) Text(i.nome) end)
end }
```

O bloco continua sendo um binding: roda de novo quando um signal lido nele
muda. Um bloco que devolve um valor dá esse valor, então funções-filho que já
existiam (`function() return Text "x" end`) não mudam. `Column(function() …
end)` também é aceito em componentes sem shorthand. Componentes construídos
dentro de um `memo` não vão para o bloco que o lê. Só entra sozinho o que é
construído durante a execução do bloco: um nó construído fora dele, ou
guardado de uma execução anterior, entra só se for passado a um componente
ou devolvido. `each` aceita só listas (um mapa não tem ordem estável) e `nil`.

Um erro dentro do bloco (inclusive o de orçamento de CPU, que pode disparar
de novo antes da limpeza) não deixa coletor para trás: o engine esvazia a
pilha de blocos a cada entrada do host (`load` e `call`).

**Tipos gerados**: `types/tessela.d.luau` sai dos schemas do vocabulário
padrão (`tessela_luau::declarations`). Um teste falha quando o arquivo
diverge dos schemas; `TESSELA_BLESS=1 cargo test -p tessela-luau declarations`
o reescreve. `widgets/marathon.d.luau` fica só com o que não vem dos schemas
(módulos `service` e `timer`, o `Meter`).

## Consequências
- Um projeto em Luau pode ter vários arquivos e usar pacotes como o `@kit`,
  desde que o pacote seja Luau: um engine não importa arquivos de outro.
- `require` deixa de ser sinal de autoridade ambiente no teste de sandbox; o
  que se testa agora é que ele só alcança arquivos do projeto
  (`luau_requires_resolve_inside_the_project_only`).
- Uma tabela vazia chega ao host como objeto JSON, não lista; os helpers do
  prelúdio devolvem `nil` quando não há filhos. Um binding da extensão que
  devolve `{}` continua falhando como antes.
- Não verificado: o `.d.luau` gerado não passou pelo luau-lsp (não instalado
  na máquina onde foi escrito).
- Os blocos são a base que uma sintaxe própria compilada para Luau usaria
  (`if`/`for` virando `when`/`each`); essa linguagem não está decidida aqui.
