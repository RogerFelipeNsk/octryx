# `octryx-core`

Tipos de domínio, identificadores validados, subjects hierárquicos, validação de contratos de task e máquina de estados do Octryx.

## JSON Schemas

Os tipos Rust são a fonte da verdade (decisão E7). Os schemas gerados ficam versionados em `schemas/` na raiz do repositório:

- `schemas/task.schema.json`
- `schemas/event.schema.json`
- `schemas/message.schema.json`
- `schemas/verdict.schema.json`

Para regenerar após alterar os tipos:

```bash
cargo run -p octryx-core --example gen-schemas
```

Um teste em `octryx-core` falha automaticamente se algum arquivo em `schemas/` estiver desatualizado.
