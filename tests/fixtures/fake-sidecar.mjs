// Fake TeamSpeak sidecar for integration tests: speaks the Cadence IPC
// protocol (stdin: length-prefixed frames; stdout: JSON lines).
import { readFileSync } from 'node:fs';

const log = (obj) => process.stdout.write(`${JSON.stringify(obj)}\n`);
const send = (cmd) => log(cmd);

log({ t: 'ready', version: 'fake-1.0' });

let buffer = Buffer.alloc(0);
const CONTROL = 0x01;
const PCM = 0x02;

process.stdin.on('data', (chunk) => {
	buffer = Buffer.concat([buffer, chunk]);
	while (buffer.length >= 5) {
		const type = buffer[0];
		const len = buffer.readUInt32BE(1);
		if (buffer.length < 5 + len) break;
		const payload = buffer.subarray(5, 5 + len);
		buffer = buffer.subarray(5 + len);
		if (type === CONTROL) {
			const cmd = JSON.parse(payload.toString('utf8'));
			handle(cmd);
		} else if (type === PCM) {
			pcmBytes += payload.length;
		}
	}
});

let pcmBytes = 0;
let connected = false;

function handle(cmd) {
	switch (cmd.t) {
		case 'ping':
			send({ t: 'pong', nonce: cmd.nonce });
			break;
		case 'connect':
			connected = true;
			send({ t: 'identity', identity: '123V' + 'A'.repeat(80) });
			send({
				t: 'state',
				connected: true,
				connecting: false,
				serverName: 'Fake Server',
				clientId: 2,
				channel: { id: 1, name: 'Default Channel' },
				nickname: cmd.nickname,
			});
			send({
				t: 'channels',
				channels: [{ id: 1, name: 'Default Channel', parentId: 0, clientCount: 3 }],
			});
			send({
				t: 'clients',
				botChannelId: 1,
				channelClients: [
					{ clientId: 2, uid: 'botuid', nickname: cmd.nickname, channelId: 1, away: false, inputMuted: false, outputMuted: false, serverGroups: [6] },
					{ clientId: 3, uid: 'user1', nickname: 'Alice', channelId: 1, away: false, inputMuted: false, outputMuted: false, serverGroups: [7] },
					{ clientId: 4, uid: 'user2', nickname: 'Bob', channelId: 1, away: true, inputMuted: false, outputMuted: true, serverGroups: [] },
				],
			});
			break;
		case 'sendChannelText':
			lastText = cmd.text;
			// Echo as an incoming channel message from Alice.
			send({ t: 'textMessage', from: { clientId: 3, uid: 'user1', nickname: 'Alice' }, targetMode: 'channel', text: cmd.text });
			break;
		case 'sendPrivateText':
			send({ t: 'textMessage', from: { clientId: 3, uid: 'user1', nickname: 'Alice' }, targetMode: 'client', text: cmd.text });
			break;
		case 'moveToChannel':
			send({ t: 'state', connected: true, connecting: false, serverName: 'Fake Server', clientId: 2, channel: { id: cmd.channelId, name: `Channel ${cmd.channelId}` } });
			break;
		case 'audioStart':
			send({ t: 'audioStarted', sampleRate: 48000, channels: cmd.channels === 'stereo' ? 2 : 1 });
			break;
		case 'stopAudio':
		case 'flushAudio':
			pcmBytes = 0;
			send({ t: 'audioStopped' });
			break;
		case 'setAway':
			send({ t: 'state', connected: true, connecting: false, serverName: 'Fake Server', clientId: 2, channel: { id: 1, name: 'Default Channel' }, nickname: 'Cadence' });
			break;
		case 'disconnect':
			connected = false;
			send({ t: 'state', connected: false, connecting: false, errorCode: 'DISCONNECTED' });
			break;
		default:
			break;
	}
}

let lastText = '';
// Periodically report the buffer level so audio flow can be tested.
setInterval(() => {
	if (pcmBytes > 0) {
		send({ t: 'audioBuffer', ms: Math.round((pcmBytes / (48000 * 2 * 2)) * 1000), high: false });
		pcmBytes = 0;
	}
}, 100).unref();

process.on('SIGTERM', () => process.exit(0));
