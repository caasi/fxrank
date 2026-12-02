var cache = {};
function F() {}
F.prototype.x = 1;
cache.k = 1;
function m1_var_redeclares_param(opts) { var opts = opts || {}; opts.x = 1; }
function m2_iife_module() { var jaws = {}; (function (jaws) { jaws.canvas = 1; })(jaws); }
