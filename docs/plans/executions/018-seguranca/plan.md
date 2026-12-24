# EXEC-018 · Uma entrega para a v0.2.0

Cada onda reúne frentes independentes. Falhas voltam à frente responsável e bloqueiam a promoção da onda. Nenhuma onda cria tag intermediária.

| Onda | Responsável | Critério para avançar |
| --- | --- | --- |
| 1. Base | Configuração, isolamento e revisão de uso | Validar precedência, perfis e casos de regressão com testes focados e clientes simulados. |
| 2. Integração | Daemon e CLI | Exercitar configuração guiada, permissões humanas, proxy por sessão, revogação e caches temporários. Conferir o comportamento padrão e as falhas de inicialização. |
| 3. Candidata | Integração | Revisar limites documentados, versão e changelog. Rodar checks completos no macOS e Linux, auditoria e verificação de dados sensíveis. |
| 4. Entrega | Publicação | PR com CI verde, merge conferido e uma tag no commit integrado. Conferir os quatro arquivos, somas, atestados e instalação temporária. |

Os testes usam diretórios descartáveis. Não invocar clientes reais, abrir o Chaves ou modificar a instalação do usuário. Registrar limitações sem transformar testes simulados em garantias sobre clientes externos.
