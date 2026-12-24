// Fixed iteration counts shared across Wind (workerd bench), QuickJS, and JSC so every engine
// in a pair executes the exact same amount of work without adaptive clock-driven loops.

export const OCTANE_ITERS = {
  Richards: 250,
  DeltaBlue: 150,
  Encrypt: 200,
  Decrypt: 16,
  RayTrace: 40,
  Earley: 32,
  Boyer: 32,
  RegExp: 16,
  Splay: 250,
  NavierStokes: 16,
  PdfJS: 4,
  Mandreel: 4,
  Gameboy: 4,
  CodeLoadClosure: 64,
  CodeLoadJQuery: 16,
  Box2D: 8,
  Typescript: 5,
  zlib: 10,
};

export const SPLAY_SETUP_CHUNKS = 400;
export const SPLAY_CHUNK_SIZE = 20;
export const MANDREEL_FRAMES = 20;

export const BUILTIN_SAMPLES = 3;
export const NOP_SAMPLES = 10;
export const ASYNC_SAMPLES = 3;
export const SINGLE_SAMPLES = 5;

export const BUILTIN_N = {
  loop: 1024000,
  call: 1024000,
  method: 1024000,
  construct: 256000,
  classFields: 256000,
  classFieldsSub: 64000,
  emptyObject: 256000,
  constructSub: 256000,
  closure: 64000,
  fnCall: 256000,
  fnApply: 256000,
  applyArguments: 256000,
  argumentsLoop: 64000,
  restSpread: 64000,
  boundCall: 256000,
  bind: 256000,
  hasOwnCall: 256000,
  hasOwn: 256000,
  keys: 64000,
  entries: 64000,
  assign: 256000,
  objectSpread: 256000,
  destructure: 256000,
  destructureArray: 256000,
  keyedGet: 1024000,
  keyedSet: 1024000,
  dictionary: 256000,
  forIn: 64000,
  forOf: 1024000,
  forEach: 256000,
  map: 256000,
  filter: 1024000,
  reduce: 1024000,
  sort: 64000,
  push: 256000,
  slice: 256000,
  indexOf: 1024000,
  concatArray: 256000,
  generator: 256000,
  iteratorNext: 256000,
  mapGetSet: 256000,
  mapForEach: 1024000,
  weakMap: 256000,
  instanceOf: 256000,
  typeOf: 1024000,
  tryCatch: 1024000,
  throwCatch: 256000,
  throwError: 64000,
  getter: 256000,
  classGetter: 256000,
  classSetter: 256000,
  functionExpr: 256000,
  globalVar: 1024000,
  sortNumbers: 256000,
  find: 256000,
  proxyGet: 256000,
  template: 256000,
  charCodeAt: 256000,
  stringIndex: 256000,
  split: 256000,
  join: 256000,
  replace: 256000,
  regexTest: 64000,
  regexReplace: 256000,
  toLowerCase: 256000,
  parseInt: 256000,
  toFixed: 256000,
  mathFloor: 1024000,
  jsonParse: 64000,
  jsonStringify: 64000,
  dateNow: 64000,
  arrayLiteral: 1024000,
  objectLiteral: 1024000,
  deleteProp: 256000,
  defineProperty: 256000,
};

export const ASYNC_N = {
  awaitValue: 64000,
  asyncCall: 64000,
  promiseThen: 64000,
  forAwait: 16000,
};

export function formatOctaneScore(value) {
  return value > 100 ? value.toFixed(0) : value.toPrecision(3);
}

export function geomMean(values) {
  let sum = 0;
  for (const v of values) sum += Math.log(v);
  return Math.exp(sum / values.length);
}
