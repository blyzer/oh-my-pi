# OQ-17: ¿seis IR nuevos, lo que ya existe, o una combinación?

Rutas: `o2:` = `origin/omp2:`; `v1:` = `/Users/enverfrancisco/repositories/omp-v19.2.1/packages/coding-agent/src/`; `v1c:` = `/Users/enverfrancisco/repositories/omp-v19.2.1/crates/`. Solo lectura; no se compiló nada.

## 1. Tabla

| Nombre (lo que querías) | ompv1 hoy | omp2 hoy | ADR 0079 |
|---|---|---|---|
| CodeIR (foto del código compartible) | Sin índice persistente; resúmenes tree-sitter por archivo (`v1:tools/read-summary.ts:22`, `v1c:ast/src/summary.rs`). LSP `v1:lsp/tool.ts:305`, `ast_grep` `v1:tools/ast-grep.ts:145`, `grep` `v1:tools/grep.ts:557` | `omp-kb` con SCIP (`o2:crates/kb/src/producer.rs:57-76`) y tree-sitter (`o2:crates/kb/src/graph/syntax.rs:75`); `omp-ast` `o2:crates/ast/src/summary.rs:73` | Reemplazado (`o2:docs/adr/0079-shared-code-index-and-query-result.md:18`) |
| QueryIR / CodeQueryIR (consulta tipada) | Cada herramienta devuelve su propio texto; sin contrato común | `Query` con `revision`, `fingerprint`, `stale` (`o2:crates/kb/src/graph.rs:115-123`); `Resolution{Scip,Syntactic}` por símbolo (`:39-43`) | `CodeQueryResult` único (`:18`) |
| DecisionIR (decisión del agente) | `resolve`/`reject` aplican o descartan un cambio preparado (`v1:tools/resolve.ts:2-8`) | `ApprovalDecision` (`o2:crates/contract/src/approvals.rs:193`); juez Accept/Reject/NeedsHuman, ADR 0053 "proposed" (`o2:docs/adr/0053-independent-verdicts.md:3,20`) | No la nombra |
| ChangeIR (cambio independiente del VCS) | Crate `vcs` git+jj (`v1c:vcs/src/lib.rs:1-6`); `/review` con `diff.ts` (`v1:extensibility/custom-commands/bundled/review/diff.ts`) | Mismo `vcs`: `Repo` (`o2:crates/vcs/src/lib.rs:57`), `DiffOptions` (`o2:crates/vcs/src/types.rs:151`), `HunkSelection` (`:221`); `merge_worktree` (`o2:crates/envd/src/workspace/operations.rs:812`); `ChangeRequest` (`o2:crates/forge/src/change.rs:63`) | Reemplazado (`:18`) |
| ReviewIR (sesión de revisión) | Revisor con `ReviewFinding` (título, prioridad P0–P3, confianza, rango de líneas: `v1:task/task-details.ts:141-149`), `ReviewSummary.overall_correctness` (`v1:task/task-details.ts:153`) y `v1:prompts/agents/reviewer.md:9-24` | `pr-review`: `Finding{area,severity,path,line,rationale}` (`o2:extensions/pr-review/src/omp_pr_review/findings.py:23-30`); publica con ticket de aprobación (`o2:extensions/pr-review/README.md:3-6`) | No la nombra |
| VerificationIR (compilar, tests, evidencia) | Diagnósticos LSP tras escribir (`v1:lsp/writethrough.ts:715`, `v1:lsp/diagnostics-ledger.ts:12`) | `green-loop` corre tests afectados (`o2:extensions/green-loop/README.md:3-4`); `Pipeline`/`Job` (`o2:crates/ci/src/run.rs:88,118`); `Check` (`o2:crates/forge/src/check.rs:58`) | Reemplazado (`:18`) |

## 2. Quién va delante

- **omp2:** índice con revisión, huella, obsolescencia y procedencia por símbolo (`graph.rs:39,115`); contratos neutrales `ForgeHost` (`o2:crates/forge/src/host.rs:31`) y `CiHost` (`o2:crates/ci/src/host.rs:25`). v1 tiene herramientas `gh-` (`v1:tools/gh-pr-diff.ts`); abstracción no verificada.
- **v1:** revisión integrada, comando `/review` con `diff.ts` y `target.ts`, frente a la extensión de omp2 con "Gaps vs frozen API" (`o2:extensions/pr-review/README.md:16-22`); diagnósticos LSP tras editar con libro de diagnósticos. Sus hallazgos llevan prioridad, confianza y rango de líneas (`v1:task/task-details.ts:141-149`); los de omp2 no (`o2:extensions/pr-review/src/omp_pr_review/findings.py:23-30`).
- **Iguales:** `vcs` git+jj; LSP y `ast_grep` existen en ambos (`o2:crates/tools/src/lsp/mod.rs:374`, `o2:crates/tools/src/ast_grep.rs`); paridad funcional no verificada.

## 3. Recomendación: (C) combinación

La propuesta (B) acierta con un solo resultado de consulta, pero sobre-reemplaza.

- **CodeIR:** tipos existentes (`omp-kb::Index`, `omp-ast`). No crear.
- **QueryIR:** sí `CodeQueryResult`, como evolución de `Query`. Hoy `Query<'a>` solo deriva `Serialize` y toma prestado del `Index` (`graph.rs:114-123`): un hijo o una herramienta no puede deserializarlo. El único llamador es el CLI (`o2:docs/research/gateway-capabilities/11-code-intelligence-and-scip-assessment.md:39`).
- **ChangeIR:** existentes (`vcs`, `merge_worktree`, `ChangeRequest`). Se vuelve tipo cuando dos crates necesiten intercambiarlo (`11-code-intelligence-and-scip-assessment.md:233`).
- **DecisionIR:** existentes (`ApprovalDecision`, juez 0053). Sin tipo nuevo.
- **VerificationIR:** `CodeQueryResult` no la sustituye: describe relaciones de código, no resultados de pruebas o CI. Hoy hay tres fuentes sin forma común (`ci`, `forge::Check`, `green-loop` cuya verdad es caché reconstruible, `green-loop/README.md:17-20`). Tipo real, dentro del ADR 0053, que la consumiría el juez.
- **ReviewIR:** tipo real, ADR aparte. v1 tiene prioridad, confianza, rango de líneas y veredicto global. omp2 tiene área y severidad, y un resumen por área con conteo de rechazados (`o2:extensions/pr-review/src/omp_pr_review/device.py:296-299`), sin confianza ni veredicto. Ninguno registra disposición, cobertura ni si el hallazgo vino de un humano o de un agente, como pide tu nota (`o2:docs/parked/2026-10-06-p14-p16-architecture-notes.md:1206-1211`).

Compromisos: (A) ahorra cuatro contratos pero deja JSON ad hoc que se rompe al consumirlo herramienta e hijos. (B) es lo más pequeño, mezcla evidencia de pruebas con consulta de código y deja sin cubrir DecisionIR y ReviewIR. (C) exige dos decisiones más (0053 y un ADR de revisión) a cambio de no inventar tipos sin consumidor.

## 4. No verificado

- v1: pruebas o verificación más allá de diagnósticos LSP; "sin índice" sale de una búsqueda de texto (`scip`, índice de código) en `packages` y `crates`, sin leer `crates/natives`.
- omp2: diagnósticos LSP tras editar, equivalente de `resolve`, tipos de journal de revisión o verificación (`o2:crates/journal/src/kind.rs:49` no enumerado).
- ADR 0053 dice "proposed" (`:3`); la investigación dice "parcialmente implementado" (`11-code-intelligence-and-scip-assessment.md:224`); no contrastado con STATUS.
- La investigación cita `merge_worktree` en `:789`; el código está en `:812`.
- `device.py` de omp2 revisado solo por búsqueda de palabras clave (`verdict|confidence|summary|disposition|coverage`), no leído entero.
- Nada medido.
