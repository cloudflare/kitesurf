
#[test]
fn slow_update_keeps_update_controls() {
    eval_cases(&[(
        r#"(function(){
var log = "";
var s = "5", sOld = s++;
var d = "5", dOld = d--;
var o = { valueOf() { log += "v"; return 4; } }, oOld = o++;
var p = { valueOf() { log += "w"; return 4; } }, pOld = p--;
var b = 1n, bOld = b++;
var c = 1n, cOld = c--;
return [sOld, s, dOld, d, oOld, o, pOld, p, log, bOld, b, cOld, c].join(",");
})()"#,
        "5,6,5,4,4,5,4,3,vw,1,2,1,0",
    )]);
}
