> Imported on 2026-12-25 from the local repository `~/repositories/omp-workbench` (no remote; commit `7ac7278`, file `migration-19.2/fabric-gap-analysis.md`), which was then deleted. Written on 2026-11-26 against omp 19.2.1 and omp-fabric 1.27.2. Not re-verified against current code. Paths under `~/repositories/omp-v19.2.1` point at an upstream clone of tag v19.2.1 that was also removed; re-clone it from that tag if needed.

# Análisis de brechas: omp-fabric 1.27.2 vs workit 2.25.5 vs bigpowers 2.96.1

Solo lectura. Fecha de la revisión: 2026-11-26. Evidencia como `ruta:línea`.

Abreviaturas de rutas:
- **F** = `~/repositories/omp-fabric-19.2` (tag v1.27.2, `git describe` = v1.27.2-1-g6082751; otro agente edita `src/ui`, no leído aquí).
- **WJ** = `/tmp/workit-pi/pkg/package/dist/workit.js`. Es un bundle de 35.118 líneas. Los módulos fuente se identifican por los comentarios `// packages/...` dentro del bundle.
- **BP** = `~/.omp/plugins/node_modules/bigpowers`.
- **OM** = `~/repositories/omp/packages/coding-agent/src`.

Límites de la evidencia:
- OM es la fuente de omp 19.0.1+345. No es necesariamente idéntica al binario instalado (19.2.x). Lo que dependa de OM se marca como tal.
- No se ejecutó ningún paquete. Todo es lectura estática de código.

---

## 1. Inventario por paquete

### 1.1 omp-fabric 1.27.2

Manifiesto: `package.json` declara `omp.extensions=["./dist/index.js"]` y `omp.skills=["./skills"]`.

**Código determinista**

| Pieza | Evidencia |
|---|---|
| Tool única `fabric_exec` (TypeScript tipado ejecutado en QuickJS; parámetros `code`, `payloads`, `tokenBudget`, `agentBudget`, `timeoutMs`) | F/src/fabric-exec-tool.ts:216, 232-260 |
| Comando `/fabric` con 24 subcomandos (`status`, `dashboard`, `chat`, `settings`, `schema`, `prewalk`, `reload`, `providers`, `agents`, `actors`, `messages`, `events`, `log`, `attach`, `stop`, `remove`, `global`, `import`, `export`, `kill`, `repairs`, `entropy`, …) | F/src/commands/fabric.ts:297-325 |
| Hooks (17 registros `omp.on`): `resources_discover`, `session_start`, `session_tree`, `input`, `agent_start`, `turn_end`, `agent_end`, `message_start`, `message_update`, `tool_call`, `tool_result` ×2, `message_end` ×2, `tool_execution_end`, `session_compact`, `context`, `before_agent_start` ×3, `session_shutdown` | F/src/index.ts:248, 519, 556, 566, 575, 579, 593, 644, 649, 653, 658, 660, 677, 689, 704, 726, 731, 761, 861, 895, 926 |
| `tool_call` / `tool_result` de la tool Fabric (autorizador y aprobación de llamadas top-level) | F/src/index.ts:267-271, 653-658; F/src/core/tool-ownership.ts:47 |
| Propiedad de tools: en `fullCodeMode` Fabric oculta las tools core y las captura para uso vía `omp.*` | F/src/index.ts:196-222, 307-315; F/src/core/system-guidance.ts:31-51 |
| Repetición de `tool_call`/`tool_result`/`tool_execution_*` para llamadas anidadas `omp.*` (los hooks de otros plugins se aplican dentro de `fabric_exec`) | F/src/providers/omp-tools-provider.ts:1226-1264 |
| Aprobaciones: sesión, clasificador automático LLM, aprobación directa de tools | F/src/core/approval-controller.ts:47,76; F/src/core/auto-approval-classifier.ts:12; F/src/core/direct-tool-approval.ts:42 |
| Lane de juicios tipados y 4 compuertas (`toolExec`, `toolOutput`, `delegation`, `skills`). **Todas desactivadas por defecto** | F/src/judgment/lane.ts:70; F/src/judgment/gates/*.ts; F/src/config.ts:613-626 |
| Agentes y actores persistentes, malla de eventos, worktrees aislados | F/src/actors/manager.ts; F/src/agents/worktree-manager.ts:32; F/src/mesh/store.ts:219 |
| Prewalk (handoff de trayectoria, continuación forzada) y compactación | F/src/prewalk/handoff.ts:137; F/src/core/compact-controller.ts:144; F/src/index.ts:593-628 |
| Estado/Schema (línea de tiempo append-only, ejecutor de evidencia) | F/src/state/store.ts:1; F/src/state/evidence-runner.ts:99; F/src/schema/controller.ts:92 |
| Entropía, memoria, codemap, reparaciones, especulación, residencia | F/src/entropy/sessions.ts:116; F/src/memory/normalize.ts:551; F/src/codemap/symbols.ts:700; F/src/repairs/compiler.ts:30; F/src/speculation/scanner.ts:124; F/src/residency/host.ts:761 |

Configuración observada del usuario: `~/.omp/agent/fabric.json` tiene `fullCodeMode: true`, `executor.autoBackground: true`, `agents.maxDepth: 3`. No habilita ningún gate de judgment.

**Skills (texto delegado al LLM): 12**

| Skill | Líneas | Descripción |
|---|---|---|
| fabric-advisor | 30 | F/skills/fabric-advisor/SKILL.md:2-3 |
| fabric-ambient | 45 | F/skills/fabric-ambient/SKILL.md:2-3 |
| fabric-council | 95 | F/skills/fabric-council/SKILL.md:2-3 |
| fabric-exec | 134 | F/skills/fabric-exec/SKILL.md:2-3 |
| fabric-fusion | 333 | F/skills/fabric-fusion/SKILL.md:2-3 |
| fabric-guide | 29 | F/skills/fabric-guide/SKILL.md:2-3 |
| fabric-rlm | 285 | F/skills/fabric-rlm/SKILL.md:2-3 |
| fabric-schema | 122 | F/skills/fabric-schema/SKILL.md:2-3 |
| fabric-spec | 43 | F/skills/fabric-spec/SKILL.md:2-3 |
| fabric-supervisor | 38 | F/skills/fabric-supervisor/SKILL.md:2-3 |
| fabric-swarm | 81 | F/skills/fabric-swarm/SKILL.md:2-3 |
| fabric-workflow | 134 | F/skills/fabric-workflow/SKILL.md:2-3 |

Las skills de Fabric describen orquestación (supervisores, swarm, council, workflow). Ninguna cubre disciplina de ingeniería (TDD, commits, revisión de código, ramas).

### 1.2 workit 2.25.5 (`@workit-dev/pi`)

Manifiesto: solo clave `pi` con `extensions:["./dist/workit.js"]` y `skills:["./skills"]`; `omp:null`. omp lo lee igual porque usa `pkg.omp ?? pkg.pi` (ver §2). **No está instalado** en `~/.omp/plugins/package.json`.

**Código determinista**

| Pieza | Evidencia |
|---|---|
| Tools `workit_task/policy/evidence/finding/decision/worker/state` (familias) | WJ:5442-5450, 33842-33852 |
| Tool `workit_context` (lectura de Git/PR/YouTrack/issues/changelog) | WJ:33853-33866 |
| Tool `workit_worker_control` y comando `/workit-worker` (solo si el proceso puede lanzar workers anidados) | WJ:34935-34958 |
| 13 comandos alias `wk-*` → `/skill:workit-*` | WJ:29687-29701, 34959-34970 |
| Hooks pi: `session_start`, `model_select`, `before_agent_start`, `agent_end`, `session_before_compact`, `session_compact`, `session_compact_failed`, `tool_call`, `tool_result`, `session_shutdown` | WJ:34971-35112 |
| Compuerta de política en `tool_call`: bash (política de ramas, raw-git, heavy-gate, rewrite de comando), write/edit (before-write gate; bloquea si el proyecto no es de confianza), read (registra la carga de skills) | WJ:33970-34022 |
| Política de rama y git crudo | WJ:21679-21712 (`rawGitPre`); WJ:21324 (push crudo a rama protegida); WJ:21468 (`push --force` sin lease); WJ:26220-26229 |
| Compuerta antes de escribir (contrato de tarea) | WJ:29340-29352 |
| Heavy-gate: reescribe comandos pesados o servidores de desarrollo a ejecución en background. Requiere el CLI `workit` en el PATH | WJ:27284-27308 (condición en 27287) |
| Stop-gate: reinyecta un mensaje si hay obligaciones pendientes (push, CI rojo, verificación). Solo corre dentro de un workspace Workit | WJ:29599-29670, 35028-35049 (guarda en 29602) |
| Detector de fallo repetido (solo comandos `workit`) | WJ:33790-33794 |
| Avisos de presupuesto y estándar en cada `tool_result` | WJ:33716-33721, 35069-35079 |
| Nudge de skills por prompt | WJ:34057, 29844 |
| Workers nativos: lanza un proceso hijo con `--mode rpc --no-session` | WJ:34203-34216 |

El hook de compactación solo borra la marca de sesión (WJ:35053-35055). No reconstruye contexto.

**Skills (LLM): 13**

`workit-architecture`, `workit-bdd`, `workit-continue`, `workit-debug`, `workit-deslop`, `workit-fanout`, `workit-implement`, `workit-retro`, `workit-review`, `workit-shape`, `workit-ship`, `workit-test-audit`, `workit-verify-app`.
- Tamaño: 45-73 líneas cada una; `SKILL.md:3` es la descripción.
- Todas mencionan vocabulario o CLI de workit (ejemplos: `workit-review` 13 menciones, `workit-deslop` 8, `workit-test-audit` 5). Portarlas implica reescribirlas.

### 1.3 bigpowers 2.96.1

Manifiesto: `pi.extensions=["extensions/omp-hooks.ts"]`, `pi.skills=["./.pi/skills"]`, `pi.prompts=["./.pi/prompts"]` (BP/package.json, bloque `pi`). El plugin figura `enabled:true` en `~/.omp/plugins/installed_plugins.json`.

El paquete instalado lleva un parche local: `~/.omp/plugins/patches/bigpowers@2.96.1.patch:1-68`. El parche **quita `git branch -D`** de todas las listas de bloqueo.

**Código determinista**

| Pieza | Evidencia |
|---|---|
| Tool `bigpowers_skill` (list/get/run) | BP/extensions/omp-hooks.ts:486-580 |
| Hook `session_start`: solo notifica "N skills loaded" | BP/extensions/omp-hooks.ts:584-587 |
| Hook `tool_call` solo para bash (`evaluateBashCall`) | BP/extensions/omp-hooks.ts:589-606, 361-398 |
| Reglas git destructivas (reset --hard, clean -f, checkout -f/`.`, restore, push -f sin lease) | BP/extensions/omp-hooks.ts:87-110, 155 |
| Bloqueo de push a main/master (salvo `GIT_BIGPOWERS_LAND=1`) | BP/extensions/omp-hooks.ts:375-377, 400-411 |
| Bloqueo de commit en main/master | BP/extensions/omp-hooks.ts:379-386 |
| Commits con Conventional Commits y asunto ≤72 caracteres | BP/extensions/omp-hooks.ts:387-395 |
| Scripts shell `hooks/pre-tool-use.sh` y `hooks/pre/bash.sh` | **No cargados por omp**: el bloque `pi` no declara `hooks`. Son superficies de Claude/Cursor |
| `bigpowers-mcp/`, `dashboard/`, `kernel/` | No cableados a omp (no están en el manifiesto) |

**Skills (LLM): 80**

- `.pi/skills` contiene 80 directorios; `skills-lock.json` lista 80 entradas.
- Muchas asumen un árbol `specs/` (state.yaml, release-plan, cápsulas de epic). Esto proviene del análisis previo y **no se re-verificó** aquí.

---

## 2. Tabla de brechas

Convenciones:
- "Enforced hoy" = ¿ya está activo cuando el paquete convive con Fabric en esta instalación?
- Evidencia de carga: omp resuelve `pkg.omp ?? pkg.pi` (OM/extensibility/extensions/directory-resolution.ts:69; OM/discovery/helpers.ts:833; OM/extensibility/plugins/manager.ts:655). Las extensiones de plugin se resuelven por `OM/extensibility/plugins/loader.ts:346-429`.
- Ese comportamiento se confirmó en OM (19.0.1+345), no en el binario instalado.

| # | Capacidad | Presente en (archivo:línea) | Det. / LLM | ¿Enforced hoy? | Recomendación | Nota de cambio de lenguaje |
|---|---|---|---|---|---|---|
| 1 | Guard de git destructivo por argv | bigpowers BP/extensions/omp-hooks.ts:87-110,155,589-606 | Det. | **Sí.** Extensión cargada vía manifiesto `pi`. También se aplica dentro de `fabric_exec` (F/src/providers/omp-tools-provider.ts:1255-1264), salvo antes del primer refresco del catálogo (sin runner, :1196-1222: no hay hooks). `branch -D` **no** se bloquea (parche) | Dejar en bigpowers. A largo plazo, mover a core omp | Lógica pura de argv; candidata a HookGate nativo (Rust). Ver §6 |
| 2 | Bloqueo commit/push en rama protegida | bigpowers :375-386; workit WJ:21324, 21694-21698 | Det. | Sí (bigpowers). workit no instalado | Dejar en bigpowers | Igual que #1 |
| 3 | Conventional Commits + asunto ≤72 | bigpowers :387-395 | Det. | Sí | Dejar en bigpowers (política opinada) | Trivial; sin beneficio en cambiar de lenguaje |
| 4 | Tool de descubrimiento de skills | bigpowers :486-580 | Det. (envoltorio) | Sí, pero redundante con `skill://` de omp | Descartar | — |
| 5 | Stop-gate: no terminar con push, CI o verificación pendientes | workit WJ:29599-29670, 35028-35049 | Det. | **No.** workit no instalado, y solo actúa en workspaces Workit (WJ:29602). Fabric no tiene equivalente: su `agent_end` solo hace prewalk y compactación (F/src/index.ts:593-628) | **Traer a Fabric una versión genérica** (verificación pendiente → mensaje de continuación), no el modelo de ledger de workit | **Sí:** control entre turnos corresponde a Directors/HookGate de omp (doc 06: "Directors for cross-turn control: REUSE"). Prototipar en TS, migrar al core |
| 6 | Circuit-breaker de fallos repetidos | workit WJ:33790-33794 (solo comandos `workit`); Fabric: `F/src/failure-progress.ts` solo formatea progreso parcial, no cuenta fallos | Det. | No | **Traer a Fabric**, generalizado a `tool_result` de cualquier tool (hook ya existe en F/src/index.ts:658-675) | TS basta; solo hash y contador |
| 7 | Before-write gate por contrato de tarea | workit WJ:29340-29352 | Det. | No | Dejar en workit; no importar (depende del ledger `.workit`) | N/A |
| 8 | Presupuesto de tokens/agentes | workit WJ:33716-33721; Fabric `tokenBudget`/`agentBudget` en F/src/fabric-exec-tool.ts:244-255 | Det. | Fabric ya lo cubre | Descartar | — |
| 9 | Nudge de skills por prompt | workit WJ:34057, 29844; Fabric: compuerta `skills` en F/src/judgment/gates/skills.ts, desactivada (F/src/config.ts:624) | Det. + LLM | No | Descartar (activar el gate es configuración, no import) | — |
| 10 | Reescritura de comandos pesados/dev-server a background | workit WJ:27284-27308 (exige CLI `workit`, :27287) | Det. | No | Descartar. Fabric ya tiene `executor.autoBackground` (`~/.omp/agent/fabric.json`) | — |
| 11 | Workers aislados en worktree | workit WJ:34203-34216; Fabric F/src/agents/worktree-manager.ts:32 | Det. | Fabric ya lo cubre | Descartar | — |
| 12 | Continuidad tras compactación | workit WJ:35053-35055 (solo limpia marca); Fabric F/src/core/compact-controller.ts:144, F/src/compaction/branch-details.ts:266 | Det. | Fabric ya lo cubre | Descartar | — |
| 13 | Ledger de evidencia/veredictos | workit `workit_evidence/finding/decision` WJ:6432-6439; Fabric F/src/state/store.ts:1, F/src/state/evidence-runner.ts:99 | Det. | Fabric ya cubre lo genérico | Descartar | — |
| 14 | Guards para edit/write y comandos no-git (rm, dd, docker, sql) | Ninguno de los tres cubre bash no-git. Fabric tiene gate `toolExec` LLM, **apagado** (F/src/config.ts:621; F/src/judgment/gates/tool-exec.ts:7-16). El plugin `@firstpick/pi-extension-safety-guard` está en `package.json` de plugins, pero **no se verificó que esté cargado ni sus reglas** | Det./LLM | Parcial / sin verificar | Mover a core omp (`approvalMode`) o activar `judgment.gates.toolExec`; no importar | Candidato a HookGate nativo |
| 15 | Skills de disciplina (TDD, review, debugging, arquitectura, ship) | bigpowers 80 skills; workit 13 skills (`workit-bdd`, `-review`, `-debug`, `-deslop`, `-test-audit`, `-architecture`) | LLM | bigpowers sí (skills cargadas); workit no | Dejar en bigpowers. De workit, evaluar 2-3 skills sin dependencia fuerte de ledger (`workit-deslop`, `workit-test-audit`, `workit-review`) | Sin cambio: texto |
| 16 | Skills de orquestación (fanout, supervisores) | workit-fanout, bigpowers `delegate-task`, `dispatch-agents` vs Fabric `fabric-swarm`, `fabric-workflow`, `fabric-supervisor` | LLM | Fabric ya cubre | Descartar | — |

---

## 3. Solapamientos y conflictos

1. **Doble guard sobre bash si se instalan workit y bigpowers juntos.**
   - bigpowers bloquea commit/push en main (BP/extensions/omp-hooks.ts:375-386).
   - workit hace lo equivalente con política de rama (WJ:21324, 21694-21698, 26220-26229).
   - Ambos registran `tool_call`; el primero que bloquee gana. Los textos de rechazo difieren (`BLOCKED:` frente a `branch_policy_denied:`).
2. **workit reescribe `event.input.command`** (WJ:33976-33977) y Fabric reenvía los argumentos tras el preflight (F/src/providers/omp-tools-provider.ts:1261). No se probó la interacción con un plugin que también reescriba. Riesgo teórico, sin evidencia de fallo.
3. **Guía contradictoria al modelo.**
   - En `fullCodeMode` Fabric ordena usar `omp.read/edit/bash` dentro de `fabric_exec` y oculta las tools core (F/src/core/system-guidance.ts:31-51; F/src/index.ts:196-222).
   - Las skills de bigpowers y workit asumen llamar `bash`, `git` o `workit` directamente.
   - Resultado: skills que dicen "ejecuta `workit ...`" chocan con la regla "usa solo `fabric_exec`". Es un conflicto de texto, no de código.
4. **Tools de plugins ocultas.** Con captura activa, tools como `bigpowers_skill` o `workit_*` pueden quedar ocultas al modelo y accesibles solo vía `omp.*` (F/src/index.ts:198-206). El análisis previo decía que omp "monta" las tools de extensión como comandos bash. En OM esto se materializa como dispositivos `xd://` (OM/tools/settings.ts:1108-1117; `~/.omp/agent/config.yml:312-313` `xdevDocs: builtins`). Ese texto previo es impreciso.
5. **Inyección de mensajes en `before_agent_start`.** workit devuelve un mensaje de contexto (WJ:35022-35026). Fabric también inyecta guía en el mismo evento (F/src/index.ts:761, 861). Hay dos fuentes de contexto en cada turno si ambos están cargados. No se midió el efecto.
6. **Selección de skills duplicada.** Compuerta `skills` de Fabric (apagada, F/src/config.ts:624) frente a nudge de workit (WJ:34057) y `using-bigpowers` (112 líneas, BP/skills/using-bigpowers/SKILL.md). Hoy solo corre bigpowers.
7. **Orquestación duplicada.** workit-fanout y bigpowers `delegate-task`/`dispatch-agents` frente a las skills de swarm y workflow de Fabric. Es texto, sin aplicación de reglas, pero el modelo recibe tres métodos distintos.

---

## 4. Procedencia

| Paquete | Origen | Evidencia |
|---|---|---|
| omp-fabric | Upstream `tickernelz/omp-fabric` (URL en `package.json`: `omp.image` apunta a `raw.githubusercontent.com/tickernelz/omp-fabric`). Tag v1.27.2. Reconoce diseño informado por `boozedog/pi-codemode`, `sigilmakes/spindle`, `Michaelliv/pi-dynamic-workflows` y `pi-code-previews` (MIT) | F/THIRD_PARTY_NOTICES.md:1-6 |
| workit | `github.com/BrainerVirus/workit`, subdirectorio `packages/workit-pi`; licencia MIT en `package.json`. El tarball solo contiene `dist/`, `skills/` y `package.json`: **sin LICENSE ni avisos de terceros**, aunque el bundle incluye `zod` (MIT, WJ:~30) | `/tmp/workit-pi/pkg/package/package.json`; listado del tarball |
| bigpowers | `github.com/danielvm-git/bigpowers`, MIT © 2026 Daniel VM. Las skills son propias salvo `simple-english`, que sintetiza `AminBlg/SimpleEnglish`, `JuanMarchetto/doc-standards-skill`, `cfcosta/writing-styles` (MIT). `cicorias/skills` es solo inspiración y no se copió texto | BP/NOTICES.md:1-35 |
| `skills-lock.json` de bigpowers | Cada entrada trae solo `description`, `sha256` (16 hex) y `path`. **No registra upstream ni versión de origen** | BP/skills-lock.json (80 entradas) |
| README de bigpowers | Reconoce a Karpathy, Superpowers (obra), Pocock y BMAD/GSD como influencias "autoescritas", sin texto copiado declarado | BP/README.md:168-171 |

Conclusión de procedencia para importar:
- Cualquier skill de bigpowers (salvo `simple-english`) es MIT de Daniel VM. Basta conservar el aviso de copyright.
- Skills de workit: MIT según `package.json`, pero sin archivo LICENSE en el tarball. Habría que tomar el aviso del repo upstream (no verificado aquí).
- Ningún hook de la lista de recomendaciones se copia de código ajeno: las recomendaciones #5 y #6 son reimplementaciones del patrón, no del código.

---

## 5. Cinco recomendaciones (valor/esfuerzo)

1. **Detector genérico de fallo repetido en Fabric** (valor medio-alto, esfuerzo bajo). Contar fallos por hash de (tool, args, salida) en el hook `tool_result` existente (F/src/index.ts:658-675). Inspirado en WJ:33790-33794. TypeScript basta.
2. **Stop-gate genérico "verificación pendiente"** (valor alto, esfuerzo medio). Cuando el modelo declara terminar y existe cambio sin comprobar, reinyectar un mensaje de continuación. Inspirado en WJ:29641-29670 y WJ:35028-35049, sin el ledger de workit. Prototipo en `agent_end` de Fabric; destino final: Director/HookGate de omp.
3. **Dejar el guard git en bigpowers y documentar la interacción** (valor medio, esfuerzo casi nulo). Ya funciona dentro de `fabric_exec` (F/src/providers/omp-tools-provider.ts:1255-1264). Añadir a la documentación de Fabric que el parche local quita `branch -D` y que, antes del primer refresco del catálogo, los hooks no se aplican (:1196-1222).
4. **Activar `judgment.gates.toolExec` o `approvalMode` en vez de importar guards** (valor medio, esfuerzo bajo, solo configuración). Cubre rm/dd/docker/sql, que ningún paquete cubre hoy (F/src/config.ts:621). Requiere medir falsos positivos.
5. **Reconciliar el texto de skills con `fullCodeMode`** (valor medio, esfuerzo medio). Si se instalan skills de workit/bigpowers, añadir una regla de equivalencia ("`bash` → `omp.bash` dentro de `fabric_exec`") en `F/src/core/system-guidance.ts`. Resuelve el conflicto #3 de la sección 3.

Descartado explícitamente: importar el ledger, el before-write gate y el heavy-gate de workit (dependen del CLI y del estado `.workit`); importar el árbol `specs/` de bigpowers.

---

## 6. Nota sobre cambio de lenguaje (investigación omp2)

Fuente: `oh-my-pi/docs/research/omp2-native-capabilities-and-composition/10-decisions-and-rationale.md:6-18` y `06-expert-package-composition.md:27-45`. Son conclusiones **propuestas**, no ADR aceptado (10-...:4 "Q7 open").

- "REUSE HookGate; no Pluggy stack" (10-...:12). La lógica de guards deterministas (#1, #2, #3, #14) es candidata natural a HookGate nativo en Rust. Es lógica pura sobre argv y rama, sin estado de sesión.
- "Directors for cross-turn control: REUSE" (06-...:37). El stop-gate (#5) y el contador de fallos (#6) son control entre turnos. Su destino a largo plazo es un Director, no una extensión TypeScript.
- "Skills must not grant authority" (10-...:10) y "Native-only enforcement" (10-...:11). Las skills de workit/bigpowers no deben llevar la aplicación de reglas. Lo que hoy es texto (p. ej. "no commits en main" en skills) debería existir solo como hook.
- Extensión Python: no hay evidencia en los documentos leídos que la favorezca para estas piezas; no se evaluó.
- Hasta que el owner resuelva Q7, mantener todo en TypeScript dentro de la extensión Fabric es reversible: ningún elemento de §5 impide la migración.

---

## 7. Verificación del análisis previo (`forks/ab-cache/evidence/bigpowers-overlap.md`)

| Afirmación previa | Estado |
|---|---|
| `omp-hooks.ts` tiene 611 líneas | **Obsoleta**: 607 líneas (parche local, `bigpowers@2.96.1.patch`) |
| G1 incluye `branch -D` / `--delete --force` | **Obsoleta**: parche local lo elimina (BP/extensions/omp-hooks.ts:92-93) |
| workit sin reglas `reset --hard` / `clean -f` | **Vigente** con workit 2.25.5 (solo aparecen cadenas de `force-with-lease`, WJ:20883, 21324, 21468). Versión previa analizada: 2.21.2 |
| "Las tools de extensión se montan como comandos bash" | **Imprecisa**: en OM son dispositivos `xd://` (OM/tools/settings.ts:1108-1117) |
| "Si un brazo solo con `fabric_exec` mantiene vivo el guard: desconocido" | **Resuelta**: sí lo mantiene (F/src/providers/omp-tools-provider.ts:1255-1264), salvo antes del primer refresco de catálogo (:1196-1222) |
| safety-guard "no cargado en ningún brazo" | **Cambió**: ahora figura en `~/.omp/plugins/package.json` (`file:`). No se verificó que esté cargado ni su conjunto de reglas |
| G2-G5 (push/commit en main, Conventional Commits, ≤72) | **Vigentes** (BP/extensions/omp-hooks.ts:375-395) |
| 80 skills, 13 skills de workit, 9 tools de workit | **Vigentes** (80 en `skills-lock.json` y `.pi/skills`; 13 alias en WJ:29687-29701; 7 familias + `workit_context` + `workit_worker_control`) |
| Peso del catálogo 22.154 caracteres | **No re-verificado** |
| `.pi/prompts` inerte en modo `-p` | **No re-verificado** |

---

## 8. Limitaciones

- Lectura estática. Ningún paquete se ejecutó.
- workit es un bundle. Las citas `WJ:línea` son del bundle, no del repo fuente.
- Comportamiento de omp tomado de OM (19.0.1+345), no del binario instalado.
- No se leyó el contenido de las 80 skills de bigpowers ni de las 12 de Fabric más allá de cabeceras y tamaños.
- Fabric: el inventario de módulos se hizo por registros y anclas de clase/función. Los subsistemas de `src/ui` (23.166 líneas) no se leyeron.
