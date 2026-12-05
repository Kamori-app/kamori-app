// The stand page starts the web app's engine worker as a module Worker and
// lets the spec send it requests.
type Reply = { type: string } & Record<string, unknown>;

const worker = new Worker("/engine-worker.js", { type: "module" });
const failed = new Promise<never>((_, reject) => {
  worker.addEventListener("error", event => reject(new Error(`The engine worker failed: ${event.message || "no message"}`)));
  worker.addEventListener("messageerror", () => reject(new Error("The engine worker sent an unreadable message")));
});

function request(message: { type: string }): Promise<Reply> {
  const reply = new Promise<Reply>(resolve => {
    const listener = (event: MessageEvent<Reply>) => {
      if (event.data?.type !== message.type) return;
      worker.removeEventListener("message", listener);
      resolve(event.data);
    };
    worker.addEventListener("message", listener);
  });
  worker.postMessage(message);
  return Promise.race([failed, reply]);
}

Object.assign(globalThis, { stand: { request } });
