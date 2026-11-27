# 0025 — `Input` edita: cursor, seleção, área de transferência e composição

## Contexto
Testado no Hyprland de verdade, o `Input` recebia teclado e acentos, mas só
acrescentava no fim: sem cursor, sem seleção, Ctrl+A ia para o guest, e teclas
mortas e métodos de entrada não funcionavam. A causa desses dois últimos era
uma só: o texto vinha de `KeyDownEvent.key_char`, e o caminho da composição no
GPUI é o `InputHandler` da janela. Sem handler registrado, o Wayland descarta
`SetMarkedText` e `InsertText` em silêncio.

O guest é sempre atrasado: o worker entrega eventos em lotes e não confirma
cada um, então o `value` de um frame pode responder a teclas de instantes
atrás. E o guest é código confinado: nada aqui pode lhe dar acesso novo.

## Decisão
- **O modelo de edição fica em `tessela-view` (`edit.rs`), sem GPUI nem
  pixels**: `TextEdit` (texto, âncora, cabeça, trecho composto), `Field` (a
  reconciliação com o `value` do guest) e `command` (o que cada tecla significa).
  Offsets são bytes em limites de grafema; a conversão para UTF-16, que é a
  unidade do `InputHandler`, está nas operações `*_utf16`.
- **O renderer só põe em volta o que é dele** (`tessela-gpui/src/field.rs`):
  desenho, ponteiro, área de transferência e o `InputHandler`.
- **Texto digitado não vem do evento de tecla.** A tecla que produz texto não
  para a propagação, e a plataforma a entrega ao handler, o mesmo caminho de
  teclas mortas e métodos de entrada. Não há patch no crate vendorizado.
- **As teclas de edição são do campo**: setas esquerda/direita, Home/End,
  Backspace/Delete (com Ctrl, por palavra), Ctrl+A/C/X/V e Shift para estender.
  O mouse também: clique, arrasto, Shift+clique, duplo (palavra), triplo (tudo).
  Ctrl no Linux, Command no macOS.
- **`onKey` continua com o resto**: cima/baixo, Tab, Escape, Page Up/Down,
  Enter modificado e os demais atalhos. Os nomes de props e eventos não mudam,
  então o contrato e o fallback do terminal são os mesmos.
- **O guest só vê texto confirmado.** O trecho em composição nunca chega a
  `onChange`, `onKey` nem `onSubmit`. Perder o foco, clicar ou enviar confirma o
  que estava sendo composto, e aí o guest é avisado.
- **Reconciliação**: com foco, um `value` que está entre o que o guest ouviu e o
  que lhe foi dito depois é eco e não desfaz nada, nem quando o texto volta a um
  valor antigo. Qualquer outro é do guest e ganha (limpar após enviar). Uma tecla
  entregue ao guest encerra a espera, porque a resposta a ela pode ser o valor que
  ele já tinha. Sem foco, o guest manda. Sem a prop `value`, o texto é do campo.

### Confinamento
- **O guest não ganha API de área de transferência.** Quem lê e escreve é o
  renderer, e só por uma tecla que o usuário apertou com o campo em foco. O
  guest fica sabendo de uma colagem como fica sabendo de uma tecla: pelo `value`.
  O host não tem hoje outras regras de área de transferência; esta é a regra.
- **O guest não escolhe o que Ctrl+C copia.** Não há prop de seleção, e trocar o
  `value` desfaz a seleção: não dá para trocar o texto debaixo dela antes da cópia.
- **`Input.secret` não sai do campo**: copiar e recortar não fazem nada,
  `text_for_range` responde nada, `accepts_text_input` é falso (o texto não vai
  para o daemon do método de entrada; teclas mortas continuam, são compostas no
  processo) e o que se desenha é uma máscara do mesmo comprimento.
- Com nada a copiar ou colar, a tecla vai para o `onKey`, como antes. Isso
  conta ao guest só que, naquele aperto, não havia seleção ou texto para colar.

## Consequências
- Ctrl+A e os atalhos com setas laterais, Home e End deixam de chegar ao
  `onKey`. Ctrl+C, Ctrl+X e Ctrl+V só chegam quando o campo não tem o que fazer
  com eles. Nenhum guest conhecido (farol, adwaita-shell) usava essas teclas.
- Um clique dentro do campo para no campo: não começa o `drag` de um `Box` em
  volta nem dispara o `onClick` dele.
- Um guest que rejeita uma mudança sem mudar o `value` deixa o texto local até
  o campo perder o foco ou mudar de novo.
- O teste do campo (`field.rs`) roda na plataforma headless do GPUI: despacho,
  layout, pintura e o handler são os reais; compositor, método de entrada e
  fontes não. Isso não substitui experimentar num Wayland de verdade: teclas
  mortas no xkb, IBus/fcitx pelo text-input-v3 e foco em layer-shell.
- Ficam de fora: seleção primária e colar com o botão do meio, placeholder com
  o campo em foco, entrada segura do macOS para `secret`.
- Depois, com o `TextArea` (ADR 0026), o campo ganhou desfazer e refazer,
  seleção por palavra e por linha e cursor piscando. Ctrl+Z, Ctrl+Shift+Z e
  Ctrl+Y são do campo enquanto ele tem histórico; sem histórico, vão para o
  `onKey` como antes.
