import {readFile} from 'node:fs/promises';
import http from 'node:http';
import {once} from 'node:events';

const environment = '({zone:Intl.DateTimeFormat().resolvedOptions().timeZone,dateLocale:Intl.DateTimeFormat().resolvedOptions().locale,numberLocale:Intl.NumberFormat().resolvedOptions().locale,language:navigator.language,languages:navigator.languages})';
const fixtureScript = await readFile(new URL('../tests/fixtures/page.js', import.meta.url), 'utf8');

export async function startFixture(name, trace = 'ip=192.0.2.1\nloc=JP', onBrowserProof, onArchiveConnect) {
  const sockets = new Set();
  let mode = "normal";
  let challenges = 0;
  const server = http.createServer((request, response) => {
    if(mode === "auth"){challenges++; response.writeHead(407,{"Proxy-Authenticate":"Basic realm=fixture"}).end();return;}
    const url = new URL(request.url, 'http://localhost');
    if (url.hostname !== 'localhost' && !url.hostname.endsWith('.harbor-probe.invalid')) {
      response.writeHead(403).end();
      return;
    }
    const proof = url.searchParams.get('proof');
    if (url.pathname === '/echo' && proof && /^[0-9a-f-]{36}$/.test(proof) && request.headers['user-agent']?.includes('Firefox/')) {
      onBrowserProof?.(proof,url.searchParams.get("failed"));
    }
    const files = {
      '/': ['text/html', '<!doctype html><meta charset="utf-8"><title>Profile probe</title><script src="/page.js" defer></script>'],
      '/format-frame': ['text/html', '<!doctype html><script>parent.postMessage(' + environment + ', "*")</script>'],
      '/page.js': ['text/javascript', fixtureScript],
      '/trace': ['text/plain', mode === 'rotate' ? 'ip=9.9.9.99\nloc=JP' : trace],
      '/cached': ['text/plain', name],
      '/echo': ['application/json', JSON.stringify({node:name, acceptLanguage:request.headers['accept-language']})],
      '/worker.js': ['text/javascript', 'postMessage(' + environment + ')'],
      '/shared.js': ['text/javascript', 'onconnect=e=>e.ports[0].postMessage(' + environment + ')'],
      '/service.js': ['text/javascript', 'oninstall=e=>e.waitUntil(self.skipWaiting()); onactivate=e=>e.waitUntil(clients.claim()); onmessage=e=>e.ports[0].postMessage(' + environment + ')'],
    };
    const file = files[url.pathname];
    if (!file) {
      response.writeHead(404).end();
      return;
    }
    response.writeHead(200, {'content-type':file[0], 'cache-control':url.pathname === '/cached' ? 'max-age=86400' : 'no-store'}).end(file[1]);
  });
  // A local echo tunnel lets the probe test a live connection across a node switch.
  server.on('connect', (request, socket, head) => {
    if(mode === "auth"){challenges++;socket.end('HTTP/1.1 407 Proxy Authentication Required\r\nProxy-Authenticate: Basic realm="fixture"\r\nContent-Length: 0\r\n\r\n');return;}
    if (onArchiveConnect && request.url === 'archive.mozilla.org:443') return onArchiveConnect(socket, head);
    const isHttp = /^(localhost|127\.0\.0\.1|[a-z0-9-]+\.harbor-probe\.invalid):\d+$/.test(request.url);
    if (!isHttp && request.url !== 'probe.invalid:443') return socket.destroy();
    socket.write('HTTP/1.1 200 Connection Established\r\n\r\n');
    if (isHttp) {
      if (head.length) socket.unshift(head);
      server.emit('connection', socket);
    } else {
      if (head.length) socket.write(head);
      socket.pipe(socket);
    }
  });
  server.on('connection', socket => {
    sockets.add(socket);
    socket.on('error', () => {});
    socket.on('close', () => sockets.delete(socket));
  });
  server.listen(0, '127.0.0.1');
  await once(server, 'listening');
  const port=server.address().port;
  return {name, port, get challenges(){return challenges;}, async setMode(next) {
    if(!["normal","down","auth","rotate"].includes(next)) throw Error("Unknown fixture mode");
    mode=next;
    for(const socket of sockets) socket.destroy();
    if(next==="down" && server.listening) await new Promise(resolve=>server.close(resolve));
    if(next!=="down" && !server.listening){server.listen(port,"127.0.0.1");await once(server,"listening");}
  }, async close() {
    for (const socket of sockets) socket.destroy();
    await new Promise(resolve => server.close(resolve));
  }};
}
