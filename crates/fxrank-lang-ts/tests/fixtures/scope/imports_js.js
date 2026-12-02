var fs = require('fs');
var cache = {};
function j1() { fs.patched = 1; cache.k = 1; }
function j2() { x = 1; var x; }
function j3() { if (true) { var y = []; } y.push(1); }
