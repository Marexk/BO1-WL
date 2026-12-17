# BO1 Zombies — Local Launcher (PC)

Launcher nativo para PC escrito en **Rust + WebView2** para jugar **Call of Duty: Black Ops Zombies** en **Single Player** y **Multijugador cooperativo WebRTC P2P directo** (hasta 4 jugadores), sin servidores intermedios ni configuración de router, y con **descarga dinámica bajo demanda** de los archivos del juego.

> Proyecto basado en [AllanLotta/bo1-zombies-coop](https://github.com/AllanLotta/bo1-zombies-coop).

## Características

- **Single Player y Multijugador nativo:** usa la interfaz y el transporte cooperativo integrado del motor (`_KB_NetInit` / `WebRTC DataChannel`).
- **Multijugador P2P directo (sin relay):** conexión directa de PC a PC mediante intercambio manual de códigos compactos de **Oferta (`BO1O-...`)** y **Respuesta (`BO1A-...`)**, sin cuentas, sin límites de ancho de banda y sin abrir puertos en el router.
- **Descarga dinámica bajo demanda:** no necesitas descargar un backup completo antes de jugar. Al abrir `bo1.exe` en una carpeta vacía, descarga automáticamente solo los archivos del menú, el motor WASM y los packs del mapa que elijas, guardándolos en caché local (`./data/`).
- **Caché inteligente compartida:** los archivos comunes del juego se guardan en `data/game/` y los específicos de cada mapa en `data/maps/<mapa>/`, evitando descargas repetidas al cambiar de mapa.
- **Modo offline:** una vez descargado un mapa, puedes iniciar con `--offline` para jugar sin conexión a internet.
- **Windowed Fullscreen (sin bordes):** alterna en cualquier momento con **`Alt + Enter`** o **`F11`**, o desde la casilla **Fullscreen** del lobby.

## Requisitos

- **Windows 10 / 11** con **Microsoft Edge WebView2 Runtime** (incluido por defecto en Windows 10/11).
- **`curl`** disponible en el `PATH` con soporte Brotli (incluido por defecto en Windows 10/11).
- **[Rust y Cargo](https://rustup.rs/)** para compilar desde el código fuente.

## Compilación

```bash
cd bo1
cargo build --release
```

El ejecutable compilado queda en:

```text
target/release/bo1.exe
```

Copia `bo1.exe` a la carpeta donde quieras guardar el juego (puede estar vacía; la carpeta `data/` se creará automáticamente al abrirlo).

## Cómo jugar en Multijugador (P2P Directo)

### Host (quien crea la partida)
1. Abre `bo1.exe`, elige **Multiplayer** y selecciona el mapa.
2. En el lobby se generará automáticamente tu código de **Oferta (`BO1O-...`)**.
3. Pulsa **Copiar Oferta** y envíasela a tu amigo por WhatsApp, Discord o cualquier chat.
4. Cuando tu amigo te devuelva su código de **Respuesta (`BO1A-...`)**, pégalo en el campo correspondiente y pulsa **Conectar**.
5. Si quieres jugar con 3 o 4 personas, usa **+ Invitar Jugador 3 / 4** para generar la siguiente Oferta.
6. Cuando todos estén listos, pulsa **Start**.

### Invitado (quien se une)
1. Abre `bo1.exe`, selecciona **Multiplayer** y pulsa **Unirse a sala (pegar Oferta)**.
2. Pega el código **`BO1O-...`** del Host y pulsa **Unirse a la sala**.
3. En el lobby se generará tu código de **Respuesta (`BO1A-...`)**; pulsa **Copiar Respuesta** y envíasela al Host.
4. Cuando el Host ya tenga tu Respuesta, pulsa **Conectar con el Host**.
5. Al establecerse el enlace P2P directo, pulsa **Ready**.

> **Nota:** si estás usando **Cloudflare WARP** o una VPN estricta, desactívala temporalmente si la conexión P2P tarda en establecerse.

## Opciones de línea de comandos

```text
bo1.exe [OPCIONES]

  --data <ruta>      Ruta personalizada para la carpeta data/
  --port <N>         Puerto HTTP local (por defecto: 18765)
  --map <slug>       Abre directamente un mapa (ej: kino, five, moon, riese)
  --offline          Desactiva la descarga dinámica de archivos faltantes
  --no-devtools      Desactiva DevTools (F12)
  --help, -h         Muestra la ayuda
```

## Estructura del proyecto

```text
bo1/
├── Cargo.toml
├── .gitignore
├── README.md
└── src/
    ├── main.rs         # Servidor HTTP/1.1 local, ventana WebView2 y enrutador
    ├── p2p.rs          # Señalización WebRTC P2P local (/bsz/rooms y WebSocket)
    ├── downloader.rs   # Descarga dinámica bajo demanda con caché en ./data/
    ├── ui_script.js    # Interfaz P2P integrada en el menú y lobby nativo
    └── relay.rs        # Código de relay WebSocket (conservado como respaldo)
```

## Créditos

- Basado en el proyecto [bo1-zombies-coop](https://github.com/AllanLotta/bo1-zombies-coop) de **AllanLotta**.
