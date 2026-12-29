import init, { run } from 'dc-web-wasm';
import { conversation, type Job, type Reply } from './agent';

const send = (reply: Reply) => self.postMessage(reply);
// One worker per turn. Termination also cancels pending fetches and approvals.
self.onmessage = async ({ data }: MessageEvent<Job>) => {
  self.onmessage = null;
  try {
    await init();
    const agent = conversation(data, action => new Promise<string>(resolve => {
      self.onmessage = ({ data }: MessageEvent<string>) => { self.onmessage = null; resolve(data); };
      send({ type: 'approval', action });
    }));
    send({ type: 'done', text: await run(agent.request, agent.execute) });
  } catch (error) {
    send({ type: 'error', text: String(error) });
  }
};
