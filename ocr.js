ObjC.import('Vision');
ObjC.import('AppKit');
function run(argv) {
  const imgPath = argv[0];
  const scale = parseFloat(argv[1]);
  const H = parseInt(argv[2]);
  const url = $.NSURL.fileURLWithPath(imgPath);
  const handler = $.VNImageRequestHandler.alloc.initWithURLOptions(url, $.NSDictionary.dictionary);
  const req = $.VNRecognizeTextRequest.alloc.init;
  req.recognitionLevel = $.VNRequestTextRecognitionLevelAccurate;
  const err = Ref();
  handler.performRequestsError($([req]), err);
  const results = req.results;
  const out = [];
  for (let i = 0; i < results.count; i++) {
    const r = results.objectAtIndex(i);
    const bb = r.boundingBox;
    const s = r.topCandidates(1).objectAtIndex(0).string.js;
    const x = bb.origin.x * scale, y = (1 - bb.origin.y - bb.size.height) * H;
    out.push({s, x: Math.round(x), y: Math.round(y), w: Math.round(bb.size.width*scale), h: Math.round(bb.size.height*H)});
  }
  out.sort((a,b)=>a.y-b.y);
  for (const o of out) console.log(`y${o.y} x${o.x} w${o.w} h${o.h} :: ${o.s}`);
}
