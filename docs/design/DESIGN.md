# dragon-tui — design reference (from Stitch)

Stitch project: `8170579946139697660` ("dragon-tui"), design system `assets/4186ae46d9e24c69b2ff3b0fee08535c` (Dragon TUI).

Screens (Stitch screen ids):
- Principal (3 columnas): `7b29f9118529466283748adc659fbfd4`
- Detalle de agente: `b9442eaae9c345b885c7035b67c5dfb2`
- Nueva conversacion (modal): `bccf5dcc78764962b13703cad5dc8264`
- Ajustes - Adaptadores: `a1f50460dd8f40949c5ff6327220394b`
- Enrage - pipeline (Refinar/Implementar/Testear/Desplegar + 4 paneles de rol): `5257318bf2ee4ab1bba4515b5ea401e0`
- Enrage - chat con miniaturas de Stitch (+ fallback sin imagenes): `0d1a82fb657f4cef9bc22baaa959ee00`
- Enrage - varias instancias por rol e interaccion: `ad2ca5d6bd234d6993fbc9534fb1fc39`
- Enrage - fotograma de la animacion de transicion: `08dae96cdd5642c98a22d6ad424a756f`
- Enrage - mensajes inter-agente (tell/ASK/RONDA/escalate, filas `Role::Peer`, feature 088): `55ee5e9afac34e39bdc6db889cbf1010`

## Palette (single source for theme.rs)
| Role | Hex |
|---|---|
| canvas background | `#0d0b0b` |
| panel surface | `#141111` |
| border (unfocused) | `#2a2423` |
| border (focused) / accent | `#ff5a1f` (dragon orange) |
| accent secondary | `#e03a1e` (dragon red) |
| text primary | `#ebe6e4` |
| text secondary | `#6e6765` |
| RUNNING | `#10b981` |
| IDLE | `#f59e0b` |
| ERROR | `#ef4444` |

## Layout
- 3 columns: Conversaciones (~22%), chat (~53%, focused border orange), Agentes corriendo (~25%).
- Box-drawing borders, no rounded corners. Selected row: orange highlight / left accent bar.
- Status bar at bottom with key hints: `Tab foco`, `Enter enviar`, `q salir`; detail view: `Esc volver`, `Enter expandir`.
- Detail view sections: header (agent, model, state badge, tokens, cost), `Razonamiento`, `Herramientas` (▸ collapsed / ▾ expanded), `Subagentes` (├─ └─ tree with status badges).
- Modal "Nueva conversacion": Agente list, Modelo, Directorio de trabajo, Titulo; [Crear] / [Cancelar].
- Ajustes: adapters table (Strata, Claude Code, Codex, Pi, Opencode) with status badge + detail pane for selected one.
