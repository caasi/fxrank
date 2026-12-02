// The only module binding is a `var` in a top-level block.
module.exports = function () { counter.n++; };
if (true) { var counter = { n: 0 }; }
