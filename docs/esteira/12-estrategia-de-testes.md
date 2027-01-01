# 12 · Estratégia de testes

Uma onda deve provar uma jornada curta. Guardar a reprodução da falha na camada mais barata que consiga detectá-la. Reservar testes gráficos completos para os caminhos críticos.

| Mudança | Verificação rápida | Quando ampliar |
|---|---|---|
| Componente React | Tipos, estados vazios, erro, teclado e eventos simulados | Navegação ou ponte alterada exige janela real |
| Cliente Rust ou protocolo | Contrato com daemon temporário e respostas antigas ou perdidas | Consumidores CLI, TUI e Desktop |
| Persistência ou política | Reinício, disputa, expiração, acessos cruzados e falhas de cofre | Suíte completa e sandbox nas plataformas afetadas |
| Índice e contexto | Casos com respostas e fontes esperadas, custo e isolamento | Comparar recuperação antes e depois |
| Board | Simulador com paginação, limites, conflitos e duplicação | Conta de teste autorizada antes de liberar conector |
| Agendamento | Relógio controlado, ciclos, reservas e retomada | Integração em repositórios temporários |
| Pacote | Instalar, iniciar, fechar e reabrir | macOS e Linux em ambiente limpo |

## Controle do custo da suíte

Começar registrando a seleção por caminhos e dependências enquanto a suíte completa roda em paralelo na CI. Comparar falhas detectadas e tempo economizado. Uma falha perdida invalida a regra e vira regressão. Se o impacto for incerto, ampliar. Exigir a suíte completa antes da release e em alterações transversais de segurança. Uma plataforma indisponível fica registrada como pendente.

Referência para o núcleo. Execute também os [testes do Desktop](../../apps/desktop/README.md) para a 0.8.

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked --no-fail-fast
python3 -B -m unittest discover -s scripts/tests
```

Usar PTYs, cofres e clientes simulados, HOME temporário, sockets locais e dados sintéticos. Testar negações em diretórios descartáveis. Não enfraquecer a sandbox para obter um resultado verde. Clientes reais e ações externas ficam em piloto autorizado.

## Desempenho por onda

| Cenário sintético proposto | Projetos | Agentes | Tarefas |
|---|---:|---:|---:|
| Individual | 1 | 3 | 10 |
| Vários projetos | 5 | 15 | 200 |
| Estresse | 20 | 50 | 2.000 |

Fixar dados, máquina, SO e revisão. Repetir inicialização fria e quente, repouso, rajada de eventos e reconexão. Registrar tempo até primeira tela útil, latência p95 evento → tela, CPU ociosa, pico de RAM, bytes do pacote, crescimento do banco e duração dos testes. Acrescentar tokens por tarefa aceita na 0.9 e chamadas ao board na 0.10. Registrar indisponibilidade de medição separadamente de zero.

Medir a primeira referência na onda A. Definir limites por plataforma com os resultados e investigar regressões por onda. Para cada piloto, guardar roteiro, revisão, resultado esperado e observado, falhas e decisão de liberar. Executar primeiro no Octryx e depois em um segundo projeto em andamento escolhido pelo operador.
