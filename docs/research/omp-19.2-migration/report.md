> Imported on 2026-12-25 from the local repository `~/repositories/omp-workbench` (no remote; commit `7ac7278`, file `migration-19.2/report.md`), which was then deleted. Written on 2026-11-26 against omp 19.2.1 and omp-fabric 1.27.2. Not re-verified against current code. Paths under `~/repositories/omp-v19.2.1` point at an upstream clone of tag v19.2.1 that was also removed; re-clone it from that tag if needed.

# Fase 1: informe (2026-11-26)

## Estado por extensión

| Extensión | Decisión | Dónde | Verificación |
|---|---|---|---|
| omp-plan-link → **omp-plan-symlink** | propia (original sin licencia) | `~/repositories/omp-plan-symlink` (main, 3 commits) | 16 tests (contrato `proposeDispatchDetails` y raíces `local://` reales); en vivo: el plan propuesto aparece enlazado en el cwd |
| @siuver/omp-confirm-interrupt → **omp-confirm-interrupt** | propia (repo 404, MIT) | `~/repositories/omp-confirm-interrupt` (main, 2 commits) | 14 tests con el decodificador real; en vivo: 1.ª Esc avisa, 2.ª interrumpe |
| @thealtoclef/omp-claude-bridge → **omp-claude-bridge** | fork | `~/repositories/omp-claude-bridge` @ `omp/migrate-19.2-reactive-tui` | 253/253; en vivo: `claude-bridge/haiku` responde |
| @firstpick/pi-extension-safety-guard | PR dual pi+omp | `~/repositories/pi-coding-agent-forge` @ `feat/omp-19.2-compat` (`200759a`) | revisor cargó el módulo en pi; en vivo en omp: `git push --force` → diálogo de bloqueo, no se ejecuta |
| omp-activities | PR upstream | `~/repositories/omp-activities` @ `feat/omp-19.2-reactive-tui` | 68/68; en vivo: `/activities` lista la llamada |
| omp-artifacts | PR upstream (0.9.0) | `~/repositories/omp-artifacts` @ `feat/omp-19.2-reactive-tui` | 19/19; en vivo: encola, `/artifacts` lista, miniatura PNG por nodo `image` |
| omp-fabric | fork + PR upstream | `~/repositories/omp-fabric-19.2` @ `feat/omp-19.2-reactive-tui` (base v1.27.2, sin parche de prompts) | src typecheck 0; build OK; en vivo: carga, `fabric_exec` ejecuta, `/fabric` abre el panel; tests en cierre |
| add-dir, web-access, cliproxyapi-provider, command-palette, compress-studio, markdown-preview, pi-lens, pi-better-edit, omp-council | **quitadas** | — | `package.json` vs respaldo: solo las previstas |

Config: 8 entradas `cliproxyapi/*` → `easycliproxy/*` en `config.yml` (ids verificados; se pierde coste por modelo).
Respaldo: `~/.omp/backups/phase1-20261126`. Arranque: `loadExtensions` 1.7–2.1 s antes y después (sin cambio medible).

## Lógica delegada al LLM

| Comportamiento | Qué decide hoy el LLM | ¿Determinista? | Dónde viviría |
|---|---|---|---|
| safety-guard: revisión automática | permitir/bloquear un comando ya clasificado | **Parcial**: categorías y rutas protegidas ya son deterministas; pasarlas a políticas nativas `deny/prompt` (`approval.ts`); el LLM solo para casos ambiguos | config nativa de omp + hook TS; en omp2, HookGate (Rust) |
| `omp compress` (nativo) | su propia lista de pérdidas y el veredicto, sin diff | **Sí**: diff y comprobación de términos conservados; el LLM solo redacta | PR a omp (TS) |
| fabric: skills workflow/spec/schema/swarm | plan del DAG, validación, transiciones de estado | **Parcial**: DAG, estado y validación en código; el LLM, cada paso | extensión TS; en omp2, ADW + Directors |
| fabric: puertas de judgment | desactivadas por defecto (`config.ts:620-625`) | **Sí** para `toolExec` (rm/dd/docker/sql): reglas, no juicio | config de fabric o política nativa |
| Fallo repetido / stop-gate de verificación (gap vs workit) | hoy nadie; el LLM decide si ya terminó | **Sí**: contador por hash (tool, args, salida) y puerta en `agent_end` | prototipo TS en fabric; destino Director |
| skills de bigpowers/workit ("no commits en main") | el modelo debería respetarlo por texto | **Sí**: como hook, no como texto (ya existe el guard git de bigpowers) | hook (HookGate en omp2) |
| omp-council | debate y convergencia de modelos | Parcial (ledger y terminación en código) | quitada |
| plan-symlink, confirm-interrupt, activities, artifacts, claude-bridge | nada | ya deterministas | — |

## Cambio de lenguaje (criterio de `oh-my-pi/docs/research/omp2-native-capabilities-and-composition`)

| Extensión | ¿Cambiar de lenguaje? | Motivo |
|---|---|---|
| safety-guard | reglas → **Rust (HookGate)** en omp2; UI se queda TS | "native-only enforcement", "REUSE HookGate" (10-decisions) |
| fabric | orquestación → **ADW (Rust) + Directors**; `fabric_exec` QuickJS se queda | "durable experts → ADW", "Directors for cross-turn control" (06, 10) |
| confirm-interrupt | mejor como **ajuste nativo** de omp que como extensión | lógica de 30 líneas sobre el binding del host |
| claude-bridge | **no** (Agent SDK solo existe en JS/Python); en omp2, extensión Python con `claude-agent-sdk-python` | ADR 0036: extensiones Python |
| activities, artifacts, plan-symlink | no | presentación pura del host |
| pasarela de modelos | **Rust** (`crates/catalog`) | medición en `gateway/usage-and-language.md` |
