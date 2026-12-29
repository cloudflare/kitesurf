// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0




const RULES: &str = r#"x
o:n=1|x:
x:
o:n=0..1|x:
o:i=0;n=1|x:
z:n=0|o:n=1|t:n=2|f:n%100=3..10|m:n%100=11..99|x:
o:n=1,5,7,8,9,10|t:n=2,3|f:n=4|m:n=6|x:
o:i=1&v=0|x:
o:i%10=1,2,5,7,8;i%100=20,50,70,80|f:i%10=3,4;i%1000=100,200,300,400,500,600,700,800,900|m:i=0;i%10=6;i%100=40,60,90|x:
o:n%10=1&n%100!11|f:n%10=2..4&n%100!12..14|m:n%10=0;n%10=5..9;n%100=11..14|x:
f:n%10=2,3&n%100!12,13|x:
z:n=0|o:n=1|x:
z:i=0|o:i=1|f:i=2,3,4,5,6|x:
o:n%10=1&n%100!11,71,91|t:n%10=2&n%100!12,72,92|f:n%10=3..4,9&n%100!10..19,70..79,90..99|m:n!0&n%1000000=0|x:
o:v=0&i%10=1&i%100!11;f%10=1&f%100!11|f:v=0&i%10=2..4&i%100!12..14;f%10=2..4&f%100!12..14|x:
o:i=1&v=0|m:e=0&i!0&i%1000000=0&v=0;e!0..5|x:
o:n=1,3|t:n=2|f:n=4|x:
o:v=0&i=1,2,3;v=0&i%10!4,6,9;v!0&f%10!4,6,9|x:
o:i=1&v=0|f:i=2..4&v=0|m:v!0|x:
z:n=0|o:n=1|t:n=2|f:n=3|m:n=6|x:
z:n=0,7,8,9|o:n=1|t:n=2|f:n=3,4|m:n=5,6|x:
o:n=1;t!0&i=0,1|x:
o:v=0&i%100=1;f%100=1|t:v=0&i%100=2;f%100=2|f:v=0&i%100=3..4;f%100=3..4|x:
o:n%10=1&n%100!11|t:n%10=2&n%100!12|f:n%10=3&n%100!13|x:
o:n=1|m:e=0&i!0&i%1000000=0&v=0;e!0..5|x:
o:i=0,1|x:
o:i=0,1|m:e=0&i!0&i%1000000=0&v=0;e!0..5|x:
o:n=1|t:n=2|f:n=3..6|m:n=7..10|x:
o:n=1,11|t:n=2,12|f:n=3..10,13..19|x:
o:n=1,11|t:n=2,12|f:n=3,13|x:
o:n=1|t:n=2,3|f:n=4|m:n=6|x:
o:v=0&i%10=1|t:v=0&i%10=2|f:v=0&i%100=0,20,40,60,80|m:v!0|x:
o:i=1&v=0;i=0&v!0|t:i=2&v=0|x:
o:n=1,5|x:
o:t=0&i%10=1&i%100!11;t%10=1&t%100!11|x:
m:n=11,8,80,800|x:
o:n=1|t:n=2|x:
o:i=1|m:i=0;i%100=2..20,40,60,80|x:
m:n%10=6;n%10=9;n%10=0&n!0|x:
o:n=1|t:n=2,3|f:n=4|x:
z:n=0|o:n=1|t:n%100=2,22,42,62,82;n%1000=0&n%100000=1000..20000,40000,60000,80000;n!0&n%1000000=100000|f:n%100=3,23,43,63,83|m:n!1&n%100=1,21,41,61,81|x:
o:n=1..4;n%100=1..4,21..24,41..44,61..64,81..84|m:n=5;n%100=5|x:
z:n=0|o:i=0,1&n!0|x:
m:n=11,8,80..89,800..899|x:
o:n%10=1&n%100!11..19|f:n%10=2..9&n%100!11..19|m:f!0|x:
z:n%10=0;n%100=11..19;v=2&f%100=11..19|o:n%10=1&n%100!11;v=2&f%10=1&f%100!11;v!2&f%10=1|x:
o:v=0&i%10=1&i%100!11;f%10=1&f%100!11|x:
o:i%10=1&i%100!11|t:i%10=2&i%100!12|m:i%10=7,8&i%100!17,18|x:
o:n=1|t:n=2|f:n=0;n%100=3..10|m:n%100=11..19|x:
o:n=1..4|x:
o:n=1,5,7..9|t:n=2,3|f:n=4|m:n=6|x:
o:i=1&v=0|f:v=0&i%10=2..4&i%100!12..14|m:v=0&i!1&i%10=0..1;v=0&i%10=5..9;v=0&i%100=12..14|x:
o:i=0..1|m:e=0&i!0&i%1000000=0&v=0;e!0..5|x:
o:i=1&v=0|f:v!0;n=0;n!1&n%100=1..19|x:
o:v=0&i%10=1&i%100!11|f:v=0&i%10=2..4&i%100!12..14|m:v=0&i%10=0;v=0&i%10=5..9;v=0&i%100=11..14|x:
o:i=0;n=1|f:n=2..10|x:
o:n=0,1;i=0&f=1|x:
o:v=0&i%100=1|t:v=0&i%100=2|f:v=0&i%100=3..4;v!0|x:
o:n=1|m:n%10=4&n%100!14|x:
o:n%10=1,2&n%100!11,12|x:
f:n%10=6,9;n=10|x:
o:n=0..1;n=11..99|x:
f:n%10=3&n%100!13|x:"#;

const RANGE_MAP: &str = "af:0 ak:1 am:2 an:0 ar:3 as:2 az:1 be:4 bg:0 bn:2 bs:5 ca:0 cs:6 cy:7 da:8 de:1 el:1 en:0 es:0 et:0 eu:0 fa:1 fi:0 fil:8 fr:2 ga:9 gl:1 gsw:1 gu:2 he:0 hi:2 hr:5 hu:1 hy:2 ia:0 id:0 io:0 is:8 it:1 ja:0 ka:a kk:1 km:0 kn:2 ko:0 ky:1 lij:1 lo:0 lt:4 lv:b mk:0 ml:1 mn:1 mr:2 ms:0 my:0 nb:0 ne:1 nl:1 no:0 or:1 pa:8 pcm:0 pl:6 ps:2 pt:2 ro:c ru:4 sc:1 scn:1 sd:1 si:2 sk:6 sl:d sq:1 sr:5 sv:0 sw:1 ta:1 te:1 th:0 tk:1 tr:1 ug:1 uk:4 ur:0 uz:1 vi:0 yue:0 zh:0 zu:2";

const RANGE_TABLES: &str = r#"xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx
xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxoxxxx
xxxxxxxoxxxxxxxxxxxxxxxxxxxxxxxxxxxx
xzzfmxxxxfmxxxxfmxxxxfmxxxxfmxxxxfmx
xxxxxxxoxfmxxxxxxxxoxfmxxoxfmxxoxfmx
xxxxxxxoxfxxxxxxxxxoxfxxxxxxxxxoxfxx
xxxxxxxxxfmxxxxxxxxxxfmxxoxfmxxoxfmx
xotfmxxxtfmxxxxfmxxxxxmxxxxxxxxotfmx
xxxxxxxoxxxxxxxxxxxxxxxxxxxxxxxoxxxx
xxxxxxxxtfmxxxxfmxxxxfmxxxxxmxxotfmx
xxxxxxxxxxxoxxxxxxxxxxxxxxxxxxxxxxxx
xoxxxxxoxxxxxxxxxxxxxxxxxxxxxxxoxxxx
xxxxxxxxxfxxxxxxxxxfxfxxxxxxxxxxxfxx
xxxxxxxftfxxxftfxxxftfxxxxxxxxxftfxx"#;

        }
    ranges: Vec<(u32, u32)>,
    }
}

fn category_index(category: &str) -> usize {
    match category {
        "zero" => 0,
        "one" => 1,
        "two" => 2,
        "few" => 3,
        "many" => 4,
        _ => 5,
    }
}

}

fn decode_id(text: &str) -> usize {
        let digit = match byte {
            b'0'..=b'9' => byte - b'0',
            b'a'..=b'z' => byte - b'a' + 10,
            b'A'..=b'Z' => byte - b'A' + 36,
            b'-' => 62,
            b'_' => 63,
            _ => 0,
        };
}

    };
}

fn category_name(code: u8) -> &'static str {
    match code {
        b'z' => "zero",
        b'o' => "one",
        b't' => "two",
        b'f' => "few",
        b'm' => "many",
        _ => "other",
    }
}


    }

        }
    }

            }
        }
    }

    }
}
