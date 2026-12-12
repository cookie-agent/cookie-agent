// Let the real daemon serve the page and its normal protocol. Hold only
// catalog.refresh calls here, so slow/partial/failed results and catalog
// notifications from another client are deterministic and stay offline.
(() => {
    const realSocket = WebSocket;
    const requests = [];
    let snapshot;
    let original;
    let active;
    let revision = 0;
    function deliver(socket, frame) {
        socket.dispatchEvent(new MessageEvent("message", {data: JSON.stringify(frame)}));
    }
    window.WebSocket = class extends realSocket {
        constructor(...args) {
            super(...args);
            this.catalogCalls = new Map();
            this.addEventListener("message", event => {
                if (!event.isTrusted) return;
                const frame = JSON.parse(event.data);
                const method = this.catalogCalls.get(frame.id);
                this.catalogCalls.delete(frame.id);
                if (method === "handshake" && frame.result && window.catalogPeerVersion) {
                    event.stopImmediatePropagation();
                    frame.result.protocol_version = window.catalogPeerVersion;
                    deliver(this, frame);
                }
                if (method === "catalog.get" && frame.result) {
                    active = this;
                    snapshot ??= frame.result.snapshot;
                    original ??= snapshot.models.find(model => model.key === "custom.local/test");
                    if (revision) {
                        event.stopImmediatePropagation();
                        frame.result.snapshot = snapshot;
                        deliver(this, frame);
                    }
                }
            });
        }
        send(data) {
            const frame = JSON.parse(data);
            if (frame.method === "catalog.refresh") {
                requests.push({socket: this, id: frame.id});
                return;
            }
            if (frame.method === "handshake" || frame.method === "catalog.get") {
                this.catalogCalls.set(frame.id, frame.method);
            }
            super.send(data);
        }
    };
    window.catalogFixture = {
        ready: () => Boolean(original),
        requests,
        reply(index, payload) {
            const {socket, id} = requests[index];
            deliver(socket, {jsonrpc: "2.0", id, ...payload});
        },
        publish(ids) {
            const previous_revision = snapshot.revision;
            snapshot = {
                ...snapshot,
                revision: `browser-fixture-${++revision}`,
                models: ids.map(id => ({...original, key: `custom.local/${id}`, display_name: `Scripted ${id}`})),
            };
            deliver(active, {jsonrpc: "2.0", method: "catalog.changed", params: {
                previous_revision, snapshot, reasons: ["catalog_refreshed"],
            }});
        },
    };
})();
