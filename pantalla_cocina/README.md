# Pantalla de cocina (Rust, nativa)

Ventana liviana (~0.9 MB) que muestra las comandas en la segunda pantalla.
Consulta cada 3 s a `GET /api/cocina/pantalla` (cabecera `X-Cocina-Token`) y suena una alarma con cada comanda nueva.

## Compilar (Windows, toolchain gnu con mingw en el PATH)
    cargo build --release      # -> target/release/pantalla_cocina.exe

## Usar
Copiar el .exe a la PC de cocina. Al abrirlo crea `config.txt` junto al .exe:

    url=https://sistcontcoffe.onrender.com
    token=<el mismo valor que COCINA_TOKEN en el servidor>
    pantalla=            # se llena sola al elegir

Primera vez: elegir la pantalla con clic o tecla 1-9. Las siguientes abre directo ahí.
Teclas: **M** cambia de pantalla, **Esc** sale.

## Servidor
Definir la variable de entorno `COCINA_TOKEN` (en Render y en local). Sin ella el endpoint responde 401.
