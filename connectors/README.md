# Conectores de boards · protocolo 1

O CLI e o Desktop usam o mesmo cliente Rust. O conector traduz autenticação, paginação, identidade, campos e capacidades. O agente recebe uma tarefa pelo daemon. Só o operador configura a origem e confirma alterações.

## Conectar uma coleção REST

Copie `rest.example.json` para fora do projeto. Ajuste a URL HTTPS para uma coleção já restrita à conta, ao board e ao grupo. No exemplo, conta e usuário são declarações do operador. Para APIs com identidade dinâmica, implemente a consulta de identidade no adaptador. Use um adaptador de confiança instalado fora do checkout que o agente modifica.

1. Defina a mesma variável `OCTRYX_DATA_DIR` nos processos do piloto. Escolha um nome de provedor, por exemplo `equipe`. Reserve `local` e `monday`. Use até 40 letras minúsculas ASCII, números, hífens ou sublinhados.
2. Inicie o serviço em um terminal com a credencial Bearer entregue na entrada padrão pelo seu gerenciador de segredos. O exemplo abaixo usa uma API sem autenticação.

```sh
mkdir -p -m 700 "$OCTRYX_DATA_DIR/connectors"
python3 -I connectors/rest.py "$HOME/.config/octryx/equipe.json" \
  "$OCTRYX_DATA_DIR/connectors/equipe.sock" </dev/null
```

3. Na pasta do projeto, em outro terminal, consulte a versão antes de cada alteração. O exemplo supõe uma base nova.

```sh
octryx board --provedor equipe listar
octryx board --provedor equipe --versao 0 conectar --board area-1 --grupo sprint \
  --descricao description --aceite criteria --responsavel assignee --status state
octryx board --provedor equipe --versao 1 sincronizar
```

O exemplo espera GET da coleção com `limit` e `cursor` opcional, resposta com `records` e `after`, e GET de `/ID` com um objeto plano. Cada item contém identificador estável e revisão que muda com qualquer edição. Para habilitar PATCH de `/ID`, inclua `"writable_status": "state"` na configuração antes da conexão. A API precisa aceitar o campo de status, If-Match e Idempotency-Key e devolver o ID. A revisão deve ter o formato esperado por If-Match. O Octryx ainda exige habilitação e confirmação explícitas.

## Implementar outra API

Use qualquer linguagem com socket Unix. Uma conexão por pedido, uma linha JSON UTF-8 em cada direção. O diretório privado e o socket pertencem ao operador. O processo atende apenas operações conhecidas. Nunca retorne tokens, corpos de erro ou comandos executáveis. Outros processos com acesso ao socket podem chamá-lo diretamente. Restrinja esse acesso no sandbox e use credenciais de menor privilégio.

```json
{"protocol":1,"request":{"op":"connect","map":{"board":"area-1","group":"sprint","description":"description","acceptance":"criteria","owner":"assignee","status":"state"}}}
{"protocol":1,"ok":true,"account":"team","user":"operator","board":"area-1","group":"sprint","name":"Piloto","missing":[],"can_publish":false}
```

Cada operação posterior recebe `connection` com conta, usuário, mapa e permissão de escrita. Verifique a identidade e repita account, user, board e group em cada resposta bem-sucedida.

| Operação | Entrada adicional | Saída adicional |
| --- | --- | --- |
| connect | map | name, missing com IDs ausentes e can_publish |
| page | limit, cursor ou null | items, cursor seguinte ou null |
| item | id | item |
| publish | id, status, expected_revision, idempotency_key | id confirmado |

Exemplo de item normalizado, sem depender das colunas do provedor original.

```json
{"id":"T-42","revision":"v7","status":"Aberta","fields":{"title":"Exportar CSV","objective":"Baixar a lista","acceptance":"Preservar acentos","owner":"Time A"}}
```

Em erro, responda `{"protocol":1,"ok":false}`. Para limites temporários inclua `retry_after` em segundos. Sem escrita segura, anuncie somente leitura. APIs com OAuth, GraphQL ou objetos aninhados podem traduzir esses formatos no próprio adaptador. O exemplo REST cobre apenas o formato descrito acima.

O piloto `scripts/pilots/board.py` exercita o CLI e o socket com transporte REST simulado. Execute em ambiente descartável com Secret Service desbloqueado, CLI no PATH e HOME e OCTRYX_DATA_DIR temporários.

Na raiz do repositório, rode `scripts/pilots/board-linux.sh` com Docker para compilar o CLI e executar esse piloto em um contêiner sem rede e com cofre temporário.
