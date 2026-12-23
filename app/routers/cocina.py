import hmac
import json
import os
from datetime import datetime, timezone

from fastapi import APIRouter, Depends, Header, HTTPException, Request
from fastapi.responses import HTMLResponse, JSONResponse

from app import bitacora
from app.db import pool
from app.deps import require_session
from app.templating import templates

router = APIRouter(prefix="/dashboard/cocina")
router_api = APIRouter()

# Solo los pedidos con productos de estas categorías hacen sonar la alarma de
# Cocina (lo demás lo prepara la barra).
CATEGORIAS_COCINA = ("COMIDA", "PASTELERÍA")
# Un llamado sin respuesta deja de mostrarse/sonar pasado este tiempo.
MINUTOS_LLAMADO = 10


def _es_htmx(request: Request) -> bool:
    return request.headers.get("HX-Request") == "true"


async def _pedidos_cocina() -> list:
    turno = await pool().fetchrow("SELECT id FROM turnos WHERE estado = 'abierto'")
    if turno:
        ordenes = await pool().fetch(
            "SELECT id, mesa, estado, creado_en, cobrado_en FROM ordenes "
            "WHERE estado = 'abierta' OR (estado = 'cobrada' AND turno_id = $1) "
            "ORDER BY creado_en DESC",
            turno["id"],
        )
    else:
        ordenes = await pool().fetch(
            "SELECT id, mesa, estado, creado_en, cobrado_en FROM ordenes "
            "WHERE estado = 'abierta' ORDER BY creado_en DESC"
        )
    items_por_orden: dict[int, list] = {}
    if ordenes:
        item_rows = await pool().fetch(
            "SELECT oi.orden_id, oi.producto_nombre, oi.cantidad, "
            "COALESCE(UPPER(p.categoria) = ANY($2::text[]), false) AS es_cocina "
            "FROM orden_items oi LEFT JOIN productos p ON p.id = oi.producto_id "
            "WHERE oi.orden_id = ANY($1::int[]) AND oi.precio_unitario >= 0 ORDER BY oi.id",
            [o["id"] for o in ordenes], list(CATEGORIAS_COCINA),
        )
        for r in item_rows:
            items_por_orden.setdefault(r["orden_id"], []).append(r)
    return [
        {
            "orden": o,
            "productos": items_por_orden.get(o["id"], []),
            "cant_cocina": sum(float(it["cantidad"]) for it in items_por_orden.get(o["id"], []) if it["es_cocina"]),
        }
        for o in ordenes
    ]


@router.get("", response_class=HTMLResponse)
async def cocina_page(request: Request, session: dict = Depends(require_session)):
    pedidos = await _pedidos_cocina()
    llamados = await _llamados_pendientes()
    return templates.TemplateResponse(
        request, "dashboard/cocina.html",
        {"session": session, "active": "cocina", "pedidos": pedidos, "llamados": llamados},
    )


@router.get("/feed", response_class=HTMLResponse)
async def cocina_feed(request: Request, session: dict = Depends(require_session)):
    pedidos = await _pedidos_cocina()
    llamados = await _llamados_pendientes()
    return templates.TemplateResponse(
        request, "partials/_cocina_feed.html", {"pedidos": pedidos, "llamados": llamados}
    )


def _serializar_pedidos(pedidos: list) -> list:
    resultado = []
    for p in pedidos:
        o = p["orden"]
        pendiente = o["estado"] == "abierta"
        hora = o["creado_en"] if pendiente else o["cobrado_en"]
        resultado.append(
            {
                "id": o["id"],
                "mesa": o["mesa"],
                "pendiente": pendiente,
                "hora": hora.isoformat() if hora else None,
                "cant_cocina": p["cant_cocina"],
                "productos": [
                    {"nombre": it["producto_nombre"], "cantidad": float(it["cantidad"]), "cocina": it["es_cocina"]}
                    for it in p["productos"]
                ],
            }
        )
    return resultado


@router_api.get("/api/cocina/pedidos")
async def cocina_pedidos_api(session: dict = Depends(require_session)):
    pedidos = await _pedidos_cocina()
    return JSONResponse(_serializar_pedidos(pedidos))


# Pantalla de comandas (programa nativo en Rust, ver pantalla_cocina/). No usa
# cookie de sesión: se autentica con el token fijo COCINA_TOKEN (variable de
# entorno) en la cabecera X-Cocina-Token. Devuelve las comandas pendientes y
# las cobradas hace menos de MINUTOS_COBRADAS, con su antigüedad en segundos.
MINUTOS_COBRADAS = 10


@router_api.get("/api/cocina/pantalla")
async def cocina_pantalla_api(x_cocina_token: str = Header(default="")):
    esperado = os.environ.get("COCINA_TOKEN", "")
    if not esperado or not hmac.compare_digest(x_cocina_token.encode(), esperado.encode()):
        raise HTTPException(status_code=401, detail="Token inválido")
    ahora = datetime.now(timezone.utc)
    salida = []
    for p in _serializar_pedidos(await _pedidos_cocina()):
        if not p["productos"]:
            continue
        hace = int((ahora - datetime.fromisoformat(p["hora"])).total_seconds()) if p["hora"] else 0
        if not p["pendiente"] and hace > MINUTOS_COBRADAS * 60:
            continue
        p["hace_seg"] = max(hace, 0)
        salida.append(p)
    fila = await pool().fetchrow(
        "SELECT payload, EXTRACT(EPOCH FROM actualizado)::bigint AS ts FROM pantalla_mostrada WHERE id = 1"
    )
    mostrada = None
    if fila and fila["payload"]:
        mostrada = json.loads(fila["payload"])
        mostrada["ts"] = fila["ts"]
    return JSONResponse({"mostrada": mostrada, "pedidos": salida})


# --- Comanda "mostrada" en la segunda pantalla -------------------------------
# El cajero la manda desde Ventas: el borrador del pedido (botón Mostrar) o una
# cuenta pendiente (clic en su fila). Es una sola fila; mandar otra la reemplaza.


async def _guardar_mostrada(payload: dict | None) -> None:
    await pool().execute(
        "INSERT INTO pantalla_mostrada (id, payload, actualizado) VALUES (1, $1::jsonb, now()) "
        "ON CONFLICT (id) DO UPDATE SET payload = EXCLUDED.payload, actualizado = now()",
        json.dumps(payload) if payload else None,
    )


@router.post("/mostrar")
async def mostrar_borrador(request: Request, session: dict = Depends(require_session)):
    datos = await request.json()
    items = []
    for it in datos.get("items", []):
        try:
            cantidad = float(it.get("cantidad", 1))
        except (TypeError, ValueError):
            continue
        try:
            precio = float(it.get("precio", 0))
        except (TypeError, ValueError):
            precio = 0.0
        nombre = str(it.get("nombre", "")).strip()[:120]
        if nombre and cantidad > 0:
            items.append({"nombre": nombre, "cantidad": cantidad, "cocina": bool(it.get("cocina")), "precio": precio})
    if not items:
        await _guardar_mostrada(None)
    else:
        await _guardar_mostrada({"mesa": str(datos.get("mesa", "")).strip()[:40], "items": items, "origen": "borrador"})
    return JSONResponse({"ok": True})


@router.post("/mostrar/orden/{orden_id}")
async def mostrar_orden(orden_id: int, session: dict = Depends(require_session)):
    orden = await pool().fetchrow("SELECT id, mesa FROM ordenes WHERE id = $1", orden_id)
    if orden is None:
        return JSONResponse({"ok": False}, status_code=404)
    filas = await pool().fetch(
        "SELECT oi.producto_nombre, oi.cantidad, oi.precio_unitario, "
        "COALESCE(UPPER(p.categoria) = ANY($2::text[]), false) AS es_cocina "
        "FROM orden_items oi LEFT JOIN productos p ON p.id = oi.producto_id "
        "WHERE oi.orden_id = $1 ORDER BY oi.id",
        orden_id, list(CATEGORIAS_COCINA),
    )
    await _guardar_mostrada({
        "mesa": orden["mesa"], "origen": "orden", "orden_id": orden_id,
        "items": [{"nombre": f["producto_nombre"], "cantidad": float(f["cantidad"]), "cocina": f["es_cocina"], "precio": float(f["precio_unitario"])} for f in filas],
    })
    return JSONResponse({"ok": True})


@router.post("/mostrar/limpiar")
async def mostrar_limpiar(session: dict = Depends(require_session)):
    await _guardar_mostrada(None)
    return JSONResponse({"ok": True})


# --- Llamar a cocina -------------------------------------------------------
# El cajero aprieta "Llamar a cocina" en la web; la app (y la pantalla web de
# Cocina) suenan y muestran el aviso; quien lo ve aprieta "Ya voy" y la caja
# ve quién viene.


async def _llamados_pendientes() -> list:
    return await pool().fetch(
        "SELECT id, llamado_por, creado_en FROM llamados_cocina "
        "WHERE visto_en IS NULL AND NOT cancelado AND creado_en > now() - make_interval(mins => $1) "
        "ORDER BY id",
        MINUTOS_LLAMADO,
    )


async def _ultimo_llamado(nombre: str):
    """El último llamado hecho por esta persona que todavía vale la pena
    mostrarle en la caja: esperando respuesta, o respondido hace menos de
    un minuto."""
    return await pool().fetchrow(
        "SELECT id, creado_en, visto_por, visto_en FROM llamados_cocina "
        "WHERE llamado_por = $1 AND NOT cancelado AND ("
        "  (visto_en IS NULL AND creado_en > now() - make_interval(mins => $2)) "
        "  OR visto_en > now() - interval '60 seconds') "
        "ORDER BY id DESC LIMIT 1",
        nombre, MINUTOS_LLAMADO,
    )


def _widget_llamar(request: Request, llamado):
    return templates.TemplateResponse(request, "partials/_llamar_cocina.html", {"llamado": llamado})


@router.get("/llamado", response_class=HTMLResponse)
async def estado_llamado(request: Request, session: dict = Depends(require_session)):
    return _widget_llamar(request, await _ultimo_llamado(session["nombre"]))


@router.post("/llamar", response_class=HTMLResponse)
async def llamar_cocina(request: Request, session: dict = Depends(require_session)):
    llamado = await _ultimo_llamado(session["nombre"])
    if llamado is None or llamado["visto_en"] is not None:
        await pool().execute("INSERT INTO llamados_cocina (llamado_por) VALUES ($1)", session["nombre"])
        await bitacora.registrar(session, "Llamó a cocina", "")
    return _widget_llamar(request, await _ultimo_llamado(session["nombre"]))


@router.post("/llamar/{llamado_id}/cancelar", response_class=HTMLResponse)
async def cancelar_llamado(request: Request, llamado_id: int, session: dict = Depends(require_session)):
    await pool().execute(
        "UPDATE llamados_cocina SET cancelado = true WHERE id = $1 AND visto_en IS NULL", llamado_id
    )
    return _widget_llamar(request, None)


async def _marcar_visto(llamado_id: int, nombre: str) -> None:
    await pool().execute(
        "UPDATE llamados_cocina SET visto_por = $2, visto_en = now() WHERE id = $1 AND visto_en IS NULL",
        llamado_id, nombre,
    )


@router.post("/llamar/{llamado_id}/visto", response_class=HTMLResponse)
async def llamado_visto_web(request: Request, llamado_id: int, session: dict = Depends(require_session)):
    await _marcar_visto(llamado_id, session["nombre"])
    return HTMLResponse("")


@router_api.get("/api/cocina/llamados")
async def llamados_api(session: dict = Depends(require_session)):
    return JSONResponse([
        {"id": l["id"], "llamado_por": l["llamado_por"], "creado_en": l["creado_en"].isoformat()}
        for l in await _llamados_pendientes()
    ])


@router_api.post("/api/cocina/llamados/{llamado_id}/visto")
async def llamado_visto_api(llamado_id: int, session: dict = Depends(require_session)):
    await _marcar_visto(llamado_id, session["nombre"])
    return JSONResponse({"ok": True})
