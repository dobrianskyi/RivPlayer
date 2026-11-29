// RivPlayer's private Unix-socket host for the Firefox translation worker.
'use strict';
const fs = require('node:fs');
const http = require('node:http');
const vm = require('node:vm');

const directory = __dirname;
const runtime = vm.createContext({
  self: {location: {href: 'file:///bergamot.js'}, addEventListener() {}},
  importScripts() {}, addEventListener() {}, console, performance,
  TextDecoder, TextEncoder, URL, setTimeout, clearTimeout,
});
for (const file of ['bergamot.js', 'worker.js']) {
  vm.runInContext(fs.readFileSync(directory + '/' + file, 'utf8'), runtime, {filename: file});
}
const utils = vm.runInContext('BergamotUtils', runtime);
function buffer(name) {
  return Uint8Array.from(fs.readFileSync(directory + '/' + name)).buffer;
}

async function main() {
  const engine = await utils.initializeWasm(buffer('bergamot-translator.wasm'));
  const models = new Map();
  const service = new engine.BlockingService({cacheSize: 0});
  function translate(text, target) {
    if (!['ru', 'en'].includes(target)) throw Error('Unsupported language');
    const source = target === 'ru' ? 'en' : 'ru';
    const pair = source + target;
    if (!models.has(pair)) {
      const languageModelFiles = {};
      const files = {model: 'model.' + pair + '.intgemm.alphas.bin',
                     vocab: 'vocab.' + pair + '.spm', lex: 'lex.50.50.' + pair + '.s2t.bin'};
      for (const [type, name] of Object.entries(files)) {
        languageModelFiles[type] = {record: {name}, buffer: buffer(name)};
      }
      models.set(pair, utils.constructSingleTranslationModel(engine, {
        sourceLanguage: source, targetLanguage: target, languageModelFiles,
      }));
    }
    const {messages, options} = utils.getTranslationArgs(engine, text.replace(/\s+/gu, ' ').trim(), false);
    let responses, first;
    try {
      responses = service.translate(models.get(pair), messages, options);
      first = responses.get(0);
      return first.getTranslatedText();
    } finally {
      first?.delete();
      responses?.delete();
      messages.delete();
      options.delete();
    }
  }
  function reply(res, code, data) {
    const body = JSON.stringify(data);
    res.writeHead(code, {'Content-Type': 'application/json', 'Content-Length': Buffer.byteLength(body)});
    res.end(body);
  }
  http.createServer(async (req, res) => {
    if (req.method === 'GET' && req.url === '/health') return reply(res, 200, {status: 'ok'});
    if (req.method !== 'POST' || req.url !== '/translate') return reply(res, 404, {});
    try {
      const parts = [];
      let length = 0;
      for await (const chunk of req) {
        length += chunk.length;
        if (length > 32768) throw Error('Subtitle is too long');
        parts.push(chunk);
      }
      const {text, target} = JSON.parse(Buffer.concat(parts));
      reply(res, 200, {text: translate(text, target)});
    } catch (error) {
      reply(res, 400, {error: {message: error.message}});
    }
  }).listen(process.argv[2]);
}
main().catch(error => { console.error(error); process.exitCode = 1; });
