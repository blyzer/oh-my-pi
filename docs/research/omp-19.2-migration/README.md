> Imported on 2026-12-25 from the local repository `~/repositories/omp-workbench` (no remote; commit `7ac7278`, file `README.md`), which was then deleted. Written on 2026-11-26 against omp 19.2.1 and omp-fabric 1.27.2. Not re-verified against current code. Paths under `~/repositories/omp-v19.2.1` point at an upstream clone of tag v19.2.1 that was also removed; re-clone it from that tag if needed.

# omp-workbench

Análisis y decisiones sobre las extensiones de omp y la pasarela de modelos.
Repo local y privado: no tiene remoto.

Cada carpeta corresponde a un repo de destino. Cuando ese repo exista, la carpeta se
mueve allí con su historial (`git subtree split --prefix=<carpeta>`) y aquí queda solo
un enlace.

## migration-19.2/: migración de las 16 extensiones a omp 19.2.1

| Archivo | Contenido |
|---|---|
| `report.md` | Informe de la fase 1: decisión por extensión, verificación, lógica determinista frente a LLM, lenguaje |
| `guide.md` | Guía de migración de pi-tui a la TUI reactiva de omp 19.2 |
| `fabric-gap-analysis.md` | Gaps de omp-fabric frente a workit 2.25.5 y bigpowers 2.96.1. También versionado en el fork `blyzer/omp-fabric`, rama `feat/omp-19.2-reactive-tui`, en `docs/` |

PRs abiertos el 2026-11-26:

| Upstream | PR | Rama |
|---|---|---|
| Firstp1ck/pi-coding-agent-forge (safety-guard) | #42 | `blyzer:feat/omp-19.2-compat` |
| Attacktive/omp-activities | #42 | `blyzer:feat/omp-19.2-reactive-tui` |
| thealtoclef/pi-claude-bridge (base `omp`) | #1 | `blyzer:pr/omp-19.2-askclaude-rows` |
| tickernelz/omp-fabric | #24 | `blyzer:pr/omp-19.2-reactive-tui` |

omp-artifacts no tiene PR. Su autor publicó el mismo día su propia migración a 19.2
(0.9.0, `63b86ed`), que conserva el visor de página completa. Desde el 2026-11-26 está
instalada la 0.9.0 de npm en lugar de nuestra rama.

## Pasarela de modelos: movida a `llm-tierbridge`

Los análisis de la pasarela (CLIProxyAPI + freellmapi + catálogo) se movieron con su
historial a `~/repositories/llm-tierbridge/docs/` el 2026-11-26 (`git subtree split`).
