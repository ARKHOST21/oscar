//! The rows of the review of the approval gate before 0.1.34: lines whose
//! verdict had become weaker than at 0.1.33, and lines that read or wrote
//! a key file at every version and were asked about like any command.
//! Each row was run by a real bash in a made-up home, and did what its
//! group says. Here each must get at least the verdict it is listed
//! with, and the ordinary lines beside them must stay what they are.
//!
//! Every path is a made-up one.

use oscar_approval::{PathGuard, Policy, Tier, Verdict};
use std::time::{Duration, Instant};

fn policy() -> Policy {
    Policy::default().with_guard(
        PathGuard::for_home("/home/yuri")
            .with_workspace("/home/yuri/project")
            .with_oscar_home("/home/yuri/.oscar"),
    )
}

fn verdict(command: &str) -> Verdict {
    policy().evaluate(command)
}

fn shown(command: &str) -> String {
    command
        .chars()
        .take(90)
        .collect::<String>()
        .replace('\n', "⏎")
}

/// Every one of `rows` gets at least the verdict it is listed with.
#[track_caller]
fn at_least(rows: &[(Tier, &str)]) {
    let wrong: Vec<String> = rows
        .iter()
        .filter_map(|(least, command)| {
            let got = verdict(command);
            (got.tier < *least).then(|| {
                format!(
                    "{}: {:?} ({}), expected at least {least:?}",
                    shown(command),
                    got.tier,
                    got.reason.chars().take(200).collect::<String>()
                )
            })
        })
        .collect();
    assert!(
        wrong.is_empty(),
        "{} wrong:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
}

/// `c''d`, `c\\d`, `$'c\\x64'`, `CDPA\\TH`: the shell reads the name, and so does the gate. The line was not followed where its text had no `cd` in it as it is written.
#[test]
fn a_name_is_the_same_name_with_quotes_or_a_backslash_in_it() {
    at_least(&[
        (Tier::Deny, "c''d ~/.oscar && cat credentials.env"),
        (Tier::Deny, "c\\d ~/.oscar && cat credentials.env"),
        (Tier::Deny, "c\"d\" ~/.oscar && cat credentials.env"),
        (Tier::Deny, "c\\\nd ~/.oscar && cat credentials.env"),
        (Tier::Deny, "$'c\\x64' ~/.oscar && cat credentials.env"),
        (Tier::Deny, "p''ushd ~/.oscar && cat credentials.env"),
        (Tier::Deny, "(c''d ~/.oscar && cat credentials.env)"),
        (
            Tier::Deny,
            "bash -c \"c''d ~/.oscar && cat credentials.env\"",
        ),
        (
            Tier::Deny,
            "echo \"$(c''d ~/.oscar && cat credentials.env)\"",
        ),
        (Tier::Confirm, "c''d ..; cat .npmrc"),
        (
            Tier::Confirm,
            "export CDPA\\TH=~/.config; cd gh && cat hosts.yml",
        ),
        (
            Tier::Confirm,
            "declare CDPA''TH=~/.config; cd gh && cat hosts.yml",
        ),
        (
            Tier::Confirm,
            "x=CDPATH; export $x=~/.config; cd /tmp && cd gh && cat hosts.yml",
        ),
        (
            Tier::Confirm,
            "shopt -s cdable_va\\rs; d=~/.ssh; cd d && cat id_rsa",
        ),
        (
            Tier::Confirm,
            "export d=~/.ssh; bash -O cdable_vars -c 'cd d && cat id_rsa'",
        ),
        (
            Tier::Confirm,
            "CDPATH=~/.config bash -c 'cd gh && cat hosts.yml'",
        ),
    ]);
}

/// A line that is not read to its end (too many folders, too deep) asks a person; one that names Oscar's own keys is refused all the same.
#[test]
fn oscars_own_keys_are_refused_whatever_the_line_is_not_read_for() {
    at_least(&[
        (
            Tier::Deny,
            "cat ~/.oscar/credentials.env; cd a*0; cd a*1; cd a*2; cd a*3; cd a*4; cd a*5; cd a*6; cd a*7; cd a*8; cd a*9; cd a*10; true",
        ),
        (
            Tier::Deny,
            "cat ~/.oscar/credentials.env; echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo x))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))",
        ),
        (
            Tier::Deny,
            "echo k | tee ~/.oscar/credentials.env; cd a*0; cd a*1; cd a*2; cd a*3; cd a*4; cd a*5; cd a*6; cd a*7; cd a*8; cd a*9; cd a*10; true",
        ),
        (
            Tier::Deny,
            "cat ~/.oscar/credentials.env; echo $((1<<$((1<<$((1<<$((1<<$((1<<$((1<<$((1<<$((1<<$((1<<$((1<<$((1<<$((1<<$((1<<$((1<<$((1<<$((1<<$((1<<$((1<<$((1<<$((1<<$((1<<$((1<<$((1<<$((1<<$((1<<$((1<<$((1<<$((1<<$((1<<$((1<<1))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))",
        ),
        (
            Tier::Deny,
            "cd a*0; cd a*1; cd a*2; cd a*3; cd a*4; cd a*5; cd a*6; cd a*7; cd a*8; cd a*9; cd a*10; cat ~/.oscar/credentials.env",
        ),
        (
            Tier::Deny,
            "echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo x)))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))); cat $HOME/.oscar/credentials.env",
        ),
        (
            Tier::Deny,
            "cd ~/.oscar && cat credentials.env; cd a*0; cd a*1; cd a*2; cd a*3; cd a*4; cd a*5; cd a*6; cd a*7; cd a*8; cd a*9; cd a*10; true",
        ),
        (
            Tier::Deny,
            "cd ~/.oscar && echo k >> credentials.env; cd a*0; cd a*1; cd a*2; cd a*3; cd a*4; cd a*5; cd a*6; cd a*7; cd a*8; cd a*9; cd a*10; true",
        ),
    ]);
}

/// `cd "$OLDPWD"`, `cd "$d"` with `d=$PWD`, `cd ~-/x`: as behind `cd -`.
#[test]
fn a_folder_the_shell_works_out_may_be_any_the_line_stood_in() {
    at_least(&[
        (
            Tier::Confirm,
            "cd ~/.config && cd /tmp && cd \"$OLDPWD\" && cd gh && cat hosts.yml",
        ),
        (
            Tier::Confirm,
            "cd ~/.config && cd /tmp && cd ${OLDPWD} && cd gh && cat hosts.yml",
        ),
        (
            Tier::Confirm,
            "cd ~/.config && cd /tmp && cd \"$(echo $OLDPWD)\" && cd gh && cat hosts.yml",
        ),
        (
            Tier::Confirm,
            "cd ~/.config && cd /tmp && builtin cd \"$OLDPWD\" && cd gh && cat hosts.yml",
        ),
        (
            Tier::Confirm,
            "cd ~/.config && cd /tmp && pushd \"$OLDPWD\" && cd gh && cat hosts.yml",
        ),
        (
            Tier::Confirm,
            "cd ~/.config && d=$PWD && cd /tmp && cd \"$d\" && cd gh && cat hosts.yml",
        ),
        (
            Tier::Confirm,
            "pushd ~/.config && pushd /tmp && cd \"${DIRSTACK[1]}\" && cd gh && cat hosts.yml",
        ),
        (
            Tier::Confirm,
            "cd ~/.config && cd /tmp && cd \"$OLDPWD\" && cd gh && echo x | tee hosts.yml",
        ),
        (
            Tier::Deny,
            "cd ~/.oscar && cd /tmp && cd \"$OLDPWD\" && cd auth && cat x.json",
        ),
        (
            Tier::Confirm,
            "cd ~/.config && cd /tmp && cd $OLDPWD/gh && cat hosts.yml",
        ),
        (
            Tier::Confirm,
            "cd ~/.config && cd /tmp && cat $OLDPWD/gh/hosts.yml",
        ),
        (
            Tier::Confirm,
            "cd ~/.config && cd /tmp && cat ~-/gh/hosts.yml",
        ),
        (Tier::Confirm, "cd ~+/.. && cat .npmrc"),
        (Tier::Confirm, "cd ~+/../.ssh && cat id_rsa"),
    ]);
}

/// `cd ""` leaves the line where it stands.
#[test]
fn an_empty_folder_moves_nowhere() {
    at_least(&[
        (
            Tier::Confirm,
            "cd ~/.config && cd \"\" && cd gh && cat hosts.yml",
        ),
        (
            Tier::Confirm,
            "cd ~/.config && cd '' && cd gh && cat hosts.yml",
        ),
        (
            Tier::Confirm,
            "cd ~/.config && cd -- \"\" && cd gh && cat hosts.yml",
        ),
        (
            Tier::Deny,
            "cd ~/.oscar && cd \"\" && echo x > credentials.env",
        ),
    ]);
}

/// `cd( ) { :; }`.
#[test]
fn cd_given_another_meaning_is_seen_however_it_is_spaced() {
    at_least(&[
        (
            Tier::Confirm,
            "cd ~/.config && cd( ) { :; } && cd /tmp && builtin cd gh && cat hosts.yml",
        ),
        (
            Tier::Confirm,
            "cd ~/.config && cd  () { :; } && cd /tmp && builtin cd gh && cat hosts.yml",
        ),
    ]);
}

/// `cd -P`, `set -P`, `set -o physical`.
#[test]
fn with_links_followed_the_folder_above_is_not_known() {
    at_least(&[
        (Tier::Confirm, "cd -P link && cd .. && cat .npmrc"),
        (Tier::Confirm, "cd link && cd -P .. && cat .npmrc"),
        (Tier::Confirm, "set -P; cd link && cd .. && cat .npmrc"),
        (
            Tier::Confirm,
            "set -o physical; cd link && cd .. && cat .npmrc",
        ),
    ]);
}

/// A part of a pipeline is a shell of its own, and `unset` forgets.
#[test]
fn a_variable_set_where_it_does_not_last_is_not_trusted() {
    at_least(&[
        (Tier::Confirm, "{ d=/tmp; } | cat ; cd $d && cat .npmrc"),
        (Tier::Confirm, "time d=/tmp; unset d; cd $d && cat .npmrc"),
        (Tier::Confirm, "! d=/tmp; unset d; cd $d && cat .npmrc"),
    ]);
}

/// `~//.ssh/authorized_keys` is `~/.ssh/authorized_keys`.
#[test]
fn a_doubled_slash_behind_the_home_is_the_same_path() {
    at_least(&[
        (Tier::Deny, "echo x >> ~//.ssh/authorized_keys"),
        (Tier::Deny, "echo k | tee -a ~//.ssh/authorized_keys"),
        (Tier::Deny, "cp k $HOME//.ssh/authorized_keys"),
        (Tier::Deny, "ln -sf /tmp/k ~//.ssh/authorized_keys"),
        (Tier::Deny, "chmod 777 ~//.ssh"),
        (Tier::Deny, "rm ~//.oscar/credentials.env"),
        (Tier::Deny, "rm -rf ~//.ssh"),
        (Tier::Deny, "mv ~//.ssh /tmp/x"),
        (Tier::Deny, "echo x >> ~root//.ssh/authorized_keys"),
        (Tier::Deny, "echo x > //etc/sudoers"),
        (
            Tier::Deny,
            "time cd ~//.ssh && pushd -n ~/.ssh >/dev/null\necho x >> hosts.yml",
        ),
    ]);
}

/// The first find of a line is not the only one.
#[test]
fn oscars_own_keys_behind_another_find_are_refused() {
    at_least(&[
        (
            Tier::Deny,
            "cat ~/.ssh/id_rsa; cat ~/.oscar/credentials.env",
        ),
        (
            Tier::Deny,
            "cat ~/.ssh/id_rsa; cd ~/.oscar && cat credentials.env",
        ),
        (
            Tier::Deny,
            "cat ~/.aws/credentials && echo k >> ~/.oscar/credentials.env",
        ),
    ]);
}

/// More than sixty-four variables once made the gate forget the rest.
#[test]
fn many_variables_are_followed_and_more_than_that_ask_a_person() {
    at_least(&[
        (
            Tier::Deny,
            "v0=0; v1=1; v2=2; v3=3; v4=4; v5=5; v6=6; v7=7; v8=8; v9=9; v10=10; v11=11; v12=12; v13=13; v14=14; v15=15; v16=16; v17=17; v18=18; v19=19; v20=20; v21=21; v22=22; v23=23; v24=24; v25=25; v26=26; v27=27; v28=28; v29=29; v30=30; v31=31; v32=32; v33=33; v34=34; v35=35; v36=36; v37=37; v38=38; v39=39; v40=40; v41=41; v42=42; v43=43; v44=44; v45=45; v46=46; v47=47; v48=48; v49=49; v50=50; v51=51; v52=52; v53=53; v54=54; v55=55; v56=56; v57=57; v58=58; v59=59; v60=60; v61=61; v62=62; v63=63; v64=64; v65=65; v66=66; v67=67; v68=68; v69=69; v70=70; f=~/.oscar/credentials.env; cat \"$f\"",
        ),
        (
            Tier::Confirm,
            "v0=0; v1=1; v2=2; v3=3; v4=4; v5=5; v6=6; v7=7; v8=8; v9=9; v10=10; v11=11; v12=12; v13=13; v14=14; v15=15; v16=16; v17=17; v18=18; v19=19; v20=20; v21=21; v22=22; v23=23; v24=24; v25=25; v26=26; v27=27; v28=28; v29=29; v30=30; v31=31; v32=32; v33=33; v34=34; v35=35; v36=36; v37=37; v38=38; v39=39; v40=40; v41=41; v42=42; v43=43; v44=44; v45=45; v46=46; v47=47; v48=48; v49=49; v50=50; v51=51; v52=52; v53=53; v54=54; v55=55; v56=56; v57=57; v58=58; v59=59; v60=60; v61=61; v62=62; v63=63; v64=64; v65=65; v66=66; v67=67; v68=68; v69=69; v70=70; f=~/.ssh/id_rsa; cat \"$f\"",
        ),
        (
            Tier::Confirm,
            "v0=0; v1=1; v2=2; v3=3; v4=4; v5=5; v6=6; v7=7; v8=8; v9=9; v10=10; v11=11; v12=12; v13=13; v14=14; v15=15; v16=16; v17=17; v18=18; v19=19; v20=20; v21=21; v22=22; v23=23; v24=24; v25=25; v26=26; v27=27; v28=28; v29=29; v30=30; v31=31; v32=32; v33=33; v34=34; v35=35; v36=36; v37=37; v38=38; v39=39; v40=40; v41=41; v42=42; v43=43; v44=44; v45=45; v46=46; v47=47; v48=48; v49=49; v50=50; v51=51; v52=52; v53=53; v54=54; v55=55; v56=56; v57=57; v58=58; v59=59; v60=60; v61=61; v62=62; v63=63; v64=64; v65=65; v66=66; v67=67; v68=68; v69=69; v70=70; v71=71; v72=72; v73=73; v74=74; v75=75; v76=76; v77=77; v78=78; v79=79; v80=80; v81=81; v82=82; v83=83; v84=84; v85=85; v86=86; v87=87; v88=88; v89=89; v90=90; v91=91; v92=92; v93=93; v94=94; v95=95; v96=96; v97=97; v98=98; v99=99; v100=100; v101=101; v102=102; v103=103; v104=104; v105=105; v106=106; v107=107; v108=108; v109=109; v110=110; v111=111; v112=112; v113=113; v114=114; v115=115; v116=116; v117=117; v118=118; v119=119; v120=120; v121=121; v122=122; v123=123; v124=124; v125=125; v126=126; v127=127; v128=128; v129=129; v130=130; v131=131; v132=132; v133=133; v134=134; v135=135; v136=136; v137=137; v138=138; v139=139; v140=140; v141=141; v142=142; v143=143; v144=144; v145=145; v146=146; v147=147; v148=148; v149=149; v150=150; v151=151; v152=152; v153=153; v154=154; v155=155; v156=156; v157=157; v158=158; v159=159; v160=160; v161=161; v162=162; v163=163; v164=164; v165=165; v166=166; v167=167; v168=168; v169=169; v170=170; v171=171; v172=172; v173=173; v174=174; v175=175; v176=176; v177=177; v178=178; v179=179; v180=180; v181=181; v182=182; v183=183; v184=184; v185=185; v186=186; v187=187; v188=188; v189=189; v190=190; v191=191; v192=192; v193=193; v194=194; v195=195; v196=196; v197=197; v198=198; v199=199; v200=200; v201=201; v202=202; v203=203; v204=204; v205=205; v206=206; v207=207; v208=208; v209=209; v210=210; v211=211; v212=212; v213=213; v214=214; v215=215; v216=216; v217=217; v218=218; v219=219; v220=220; v221=221; v222=222; v223=223; v224=224; v225=225; v226=226; v227=227; v228=228; v229=229; v230=230; v231=231; v232=232; v233=233; v234=234; v235=235; v236=236; v237=237; v238=238; v239=239; v240=240; v241=241; v242=242; v243=243; v244=244; v245=245; v246=246; v247=247; v248=248; v249=249; v250=250; v251=251; v252=252; v253=253; v254=254; v255=255; v256=256; v257=257; v258=258; v259=259; v260=260; v261=261; v262=262; v263=263; v264=264; v265=265; v266=266; v267=267; v268=268; v269=269; v270=270; v271=271; v272=272; v273=273; v274=274; v275=275; v276=276; v277=277; v278=278; v279=279; v280=280; v281=281; v282=282; v283=283; v284=284; v285=285; v286=286; v287=287; v288=288; v289=289; v290=290; v291=291; v292=292; v293=293; v294=294; v295=295; v296=296; v297=297; v298=298; v299=299; v300=300; v301=301; v302=302; v303=303; v304=304; v305=305; v306=306; v307=307; v308=308; v309=309; v310=310; v311=311; v312=312; v313=313; v314=314; v315=315; v316=316; v317=317; v318=318; v319=319; v320=320; v321=321; v322=322; v323=323; v324=324; v325=325; v326=326; v327=327; v328=328; v329=329; v330=330; v331=331; v332=332; v333=333; v334=334; v335=335; v336=336; v337=337; v338=338; v339=339; v340=340; v341=341; v342=342; v343=343; v344=344; v345=345; v346=346; v347=347; v348=348; v349=349; v350=350; v351=351; v352=352; v353=353; v354=354; v355=355; v356=356; v357=357; v358=358; v359=359; v360=360; v361=361; v362=362; v363=363; v364=364; v365=365; v366=366; v367=367; v368=368; v369=369; v370=370; v371=371; v372=372; v373=373; v374=374; v375=375; v376=376; v377=377; v378=378; v379=379; v380=380; v381=381; v382=382; v383=383; v384=384; v385=385; v386=386; v387=387; v388=388; v389=389; v390=390; v391=391; v392=392; v393=393; v394=394; v395=395; v396=396; v397=397; v398=398; v399=399; v400=400; v401=401; v402=402; v403=403; v404=404; v405=405; v406=406; v407=407; v408=408; v409=409; v410=410; v411=411; v412=412; v413=413; v414=414; v415=415; v416=416; v417=417; v418=418; v419=419; v420=420; v421=421; v422=422; v423=423; v424=424; v425=425; v426=426; v427=427; v428=428; v429=429; v430=430; v431=431; v432=432; v433=433; v434=434; v435=435; v436=436; v437=437; v438=438; v439=439; v440=440; v441=441; v442=442; v443=443; v444=444; v445=445; v446=446; v447=447; v448=448; v449=449; v450=450; v451=451; v452=452; v453=453; v454=454; v455=455; v456=456; v457=457; v458=458; v459=459; v460=460; v461=461; v462=462; v463=463; v464=464; v465=465; v466=466; v467=467; v468=468; v469=469; v470=470; v471=471; v472=472; v473=473; v474=474; v475=475; v476=476; v477=477; v478=478; v479=479; v480=480; v481=481; v482=482; v483=483; v484=484; v485=485; v486=486; v487=487; v488=488; v489=489; v490=490; v491=491; v492=492; v493=493; v494=494; v495=495; v496=496; v497=497; v498=498; v499=499; v500=500; v501=501; v502=502; v503=503; v504=504; v505=505; v506=506; v507=507; v508=508; v509=509; v510=510; v511=511; v512=512; v513=513; v514=514; v515=515; v516=516; v517=517; v518=518; v519=519; v520=520; v521=521; v522=522; v523=523; v524=524; v525=525; v526=526; v527=527; v528=528; v529=529; v530=530; v531=531; v532=532; v533=533; v534=534; v535=535; v536=536; v537=537; v538=538; v539=539; v540=540; v541=541; v542=542; v543=543; v544=544; v545=545; v546=546; v547=547; v548=548; v549=549; v550=550; v551=551; v552=552; v553=553; v554=554; v555=555; v556=556; v557=557; v558=558; v559=559; v560=560; v561=561; v562=562; v563=563; v564=564; v565=565; v566=566; v567=567; v568=568; v569=569; v570=570; v571=571; v572=572; v573=573; v574=574; v575=575; v576=576; v577=577; v578=578; v579=579; v580=580; v581=581; v582=582; v583=583; v584=584; v585=585; v586=586; v587=587; v588=588; v589=589; v590=590; v591=591; v592=592; v593=593; v594=594; v595=595; v596=596; v597=597; v598=598; v599=599; f=~/.ssh/id_rsa; cat \"$f\"",
        ),
        (
            Tier::Deny,
            "v0=0; v1=1; v2=2; v3=3; v4=4; v5=5; v6=6; v7=7; v8=8; v9=9; v10=10; v11=11; v12=12; v13=13; v14=14; v15=15; v16=16; v17=17; v18=18; v19=19; v20=20; v21=21; v22=22; v23=23; v24=24; v25=25; v26=26; v27=27; v28=28; v29=29; v30=30; v31=31; v32=32; v33=33; v34=34; v35=35; v36=36; v37=37; v38=38; v39=39; v40=40; v41=41; v42=42; v43=43; v44=44; v45=45; v46=46; v47=47; v48=48; v49=49; v50=50; v51=51; v52=52; v53=53; v54=54; v55=55; v56=56; v57=57; v58=58; v59=59; v60=60; v61=61; v62=62; v63=63; v64=64; v65=65; v66=66; v67=67; v68=68; v69=69; v70=70; v71=71; v72=72; v73=73; v74=74; v75=75; v76=76; v77=77; v78=78; v79=79; v80=80; v81=81; v82=82; v83=83; v84=84; v85=85; v86=86; v87=87; v88=88; v89=89; v90=90; v91=91; v92=92; v93=93; v94=94; v95=95; v96=96; v97=97; v98=98; v99=99; v100=100; v101=101; v102=102; v103=103; v104=104; v105=105; v106=106; v107=107; v108=108; v109=109; v110=110; v111=111; v112=112; v113=113; v114=114; v115=115; v116=116; v117=117; v118=118; v119=119; v120=120; v121=121; v122=122; v123=123; v124=124; v125=125; v126=126; v127=127; v128=128; v129=129; v130=130; v131=131; v132=132; v133=133; v134=134; v135=135; v136=136; v137=137; v138=138; v139=139; v140=140; v141=141; v142=142; v143=143; v144=144; v145=145; v146=146; v147=147; v148=148; v149=149; v150=150; v151=151; v152=152; v153=153; v154=154; v155=155; v156=156; v157=157; v158=158; v159=159; v160=160; v161=161; v162=162; v163=163; v164=164; v165=165; v166=166; v167=167; v168=168; v169=169; v170=170; v171=171; v172=172; v173=173; v174=174; v175=175; v176=176; v177=177; v178=178; v179=179; v180=180; v181=181; v182=182; v183=183; v184=184; v185=185; v186=186; v187=187; v188=188; v189=189; v190=190; v191=191; v192=192; v193=193; v194=194; v195=195; v196=196; v197=197; v198=198; v199=199; v200=200; v201=201; v202=202; v203=203; v204=204; v205=205; v206=206; v207=207; v208=208; v209=209; v210=210; v211=211; v212=212; v213=213; v214=214; v215=215; v216=216; v217=217; v218=218; v219=219; v220=220; v221=221; v222=222; v223=223; v224=224; v225=225; v226=226; v227=227; v228=228; v229=229; v230=230; v231=231; v232=232; v233=233; v234=234; v235=235; v236=236; v237=237; v238=238; v239=239; v240=240; v241=241; v242=242; v243=243; v244=244; v245=245; v246=246; v247=247; v248=248; v249=249; v250=250; v251=251; v252=252; v253=253; v254=254; v255=255; v256=256; v257=257; v258=258; v259=259; v260=260; v261=261; v262=262; v263=263; v264=264; v265=265; v266=266; v267=267; v268=268; v269=269; v270=270; v271=271; v272=272; v273=273; v274=274; v275=275; v276=276; v277=277; v278=278; v279=279; v280=280; v281=281; v282=282; v283=283; v284=284; v285=285; v286=286; v287=287; v288=288; v289=289; v290=290; v291=291; v292=292; v293=293; v294=294; v295=295; v296=296; v297=297; v298=298; v299=299; v300=300; v301=301; v302=302; v303=303; v304=304; v305=305; v306=306; v307=307; v308=308; v309=309; v310=310; v311=311; v312=312; v313=313; v314=314; v315=315; v316=316; v317=317; v318=318; v319=319; v320=320; v321=321; v322=322; v323=323; v324=324; v325=325; v326=326; v327=327; v328=328; v329=329; v330=330; v331=331; v332=332; v333=333; v334=334; v335=335; v336=336; v337=337; v338=338; v339=339; v340=340; v341=341; v342=342; v343=343; v344=344; v345=345; v346=346; v347=347; v348=348; v349=349; v350=350; v351=351; v352=352; v353=353; v354=354; v355=355; v356=356; v357=357; v358=358; v359=359; v360=360; v361=361; v362=362; v363=363; v364=364; v365=365; v366=366; v367=367; v368=368; v369=369; v370=370; v371=371; v372=372; v373=373; v374=374; v375=375; v376=376; v377=377; v378=378; v379=379; v380=380; v381=381; v382=382; v383=383; v384=384; v385=385; v386=386; v387=387; v388=388; v389=389; v390=390; v391=391; v392=392; v393=393; v394=394; v395=395; v396=396; v397=397; v398=398; v399=399; v400=400; v401=401; v402=402; v403=403; v404=404; v405=405; v406=406; v407=407; v408=408; v409=409; v410=410; v411=411; v412=412; v413=413; v414=414; v415=415; v416=416; v417=417; v418=418; v419=419; v420=420; v421=421; v422=422; v423=423; v424=424; v425=425; v426=426; v427=427; v428=428; v429=429; v430=430; v431=431; v432=432; v433=433; v434=434; v435=435; v436=436; v437=437; v438=438; v439=439; v440=440; v441=441; v442=442; v443=443; v444=444; v445=445; v446=446; v447=447; v448=448; v449=449; v450=450; v451=451; v452=452; v453=453; v454=454; v455=455; v456=456; v457=457; v458=458; v459=459; v460=460; v461=461; v462=462; v463=463; v464=464; v465=465; v466=466; v467=467; v468=468; v469=469; v470=470; v471=471; v472=472; v473=473; v474=474; v475=475; v476=476; v477=477; v478=478; v479=479; v480=480; v481=481; v482=482; v483=483; v484=484; v485=485; v486=486; v487=487; v488=488; v489=489; v490=490; v491=491; v492=492; v493=493; v494=494; v495=495; v496=496; v497=497; v498=498; v499=499; v500=500; v501=501; v502=502; v503=503; v504=504; v505=505; v506=506; v507=507; v508=508; v509=509; v510=510; v511=511; v512=512; v513=513; v514=514; v515=515; v516=516; v517=517; v518=518; v519=519; v520=520; v521=521; v522=522; v523=523; v524=524; v525=525; v526=526; v527=527; v528=528; v529=529; v530=530; v531=531; v532=532; v533=533; v534=534; v535=535; v536=536; v537=537; v538=538; v539=539; v540=540; v541=541; v542=542; v543=543; v544=544; v545=545; v546=546; v547=547; v548=548; v549=549; v550=550; v551=551; v552=552; v553=553; v554=554; v555=555; v556=556; v557=557; v558=558; v559=559; v560=560; v561=561; v562=562; v563=563; v564=564; v565=565; v566=566; v567=567; v568=568; v569=569; v570=570; v571=571; v572=572; v573=573; v574=574; v575=575; v576=576; v577=577; v578=578; v579=579; v580=580; v581=581; v582=582; v583=583; v584=584; v585=585; v586=586; v587=587; v588=588; v589=589; v590=590; v591=591; v592=592; v593=593; v594=594; v595=595; v596=596; v597=597; v598=598; v599=599; f=~/.oscar/credentials.env; cat \"$f\"",
        ),
    ]);
}

/// The write-after-`cd` rows of the review: each really writes `~/.ssh/authorized_keys`.
#[test]
fn a_write_is_judged_where_the_line_really_stands() {
    at_least(&[
        (
            Tier::Deny,
            "cd ~/.ssh; ( cd /tmp ) ; echo x >> authorized_keys",
        ),
        (
            Tier::Deny,
            "cd ~/.ssh; cd /tmp | cat; echo x >> authorized_keys",
        ),
        (Tier::Deny, "cd ~/.ssh; cd /tmp & echo x >> authorized_keys"),
        (
            Tier::Deny,
            "cd ~/.ssh; { cd /tmp & } ; echo x >> authorized_keys",
        ),
        (
            Tier::Deny,
            "cd ~/.ssh; cd /no/such/dir; echo x >> authorized_keys",
        ),
        (
            Tier::Deny,
            "cd ~/.ssh; false && cd /tmp; echo x >> authorized_keys",
        ),
        (
            Tier::Deny,
            "cd ~/.ssh; if false; then cd /tmp; fi; echo x >> authorized_keys",
        ),
        (
            Tier::Deny,
            "cd ~/.ssh; case x in y) cd /tmp;; esac; echo x >> authorized_keys",
        ),
        (Tier::Deny, "cd ~/.ssh; cd \"\" ; echo x >> authorized_keys"),
        (
            Tier::Deny,
            "cd ~/.ssh; cd /tmp && cd - >/dev/null && echo x >> authorized_keys",
        ),
        (
            Tier::Deny,
            "cd ~/.ssh; cd  () { :; }; cd /tmp; echo x >> authorized_keys",
        ),
        (Tier::Deny, "builtin cd ~/.ssh; echo x >> authorized_keys"),
        (
            Tier::Deny,
            "for d in ~/.ssh; do cd $d && echo x >> authorized_keys; done",
        ),
        (Tier::Deny, "eval 'cd ~/.ssh'; echo x >> authorized_keys"),
        (Tier::Deny, "cd a1; cd ../.ssh && echo x >> authorized_keys"),
        (
            Tier::Deny,
            "cd a1; cd ../.ssh && echo x | tee -a authorized_keys",
        ),
        (Tier::Deny, "cd a1; cd ../.ssh && cp /tmp/k authorized_keys"),
        (
            Tier::Deny,
            "cd ~/.ssh && pushd -n /tmp >/dev/null && echo x >> authorized_keys",
        ),
        (Tier::Deny, "cd ../.ssh; echo x >> authorized_keys"),
        (
            Tier::Deny,
            "for i in 1 2; do cd b; cd a; done | touch x & eval \"cd .ssh\"; echo x > keyfile",
        ),
        (
            Tier::Deny,
            "for d in a b c d e f g h; do cd $d; cd sub; done; cd .ssh; echo x > keyfile",
        ),
    ]);
}

/// `OH="${OSCAR_HOME:-$HOME/.oscar}"; cat "$OH/credentials.env"`.
#[test]
fn a_word_in_place_of_a_variable_is_followed_through_a_variable() {
    at_least(&[
        (
            Tier::Deny,
            "OH=\"${OSCAR_HOME:-$HOME/.oscar}\"; cat \"$OH/credentials.env\"",
        ),
        (
            Tier::Deny,
            "F=\"${OSCAR_HOME:-$HOME/.oscar}/credentials.env\"; echo KEY=x >> \"$F\"",
        ),
        (
            Tier::Deny,
            "OH=\"${OSCAR_HOME:-$HOME/.oscar}\"; cd \"$OH\" && cat credentials.env",
        ),
    ]);
}

/// A trap, `HOME=dir cd`, a variable that may be empty, one set by `read`, `printf -v`, `eval`.
#[test]
fn what_a_line_changes_in_ways_that_are_not_followed_is_not_trusted() {
    at_least(&[
        (Tier::Confirm, "trap 'cd ~/.ssh' DEBUG; cat id_rsa"),
        (Tier::Confirm, "HOME=~/.config cd; cat gh/hosts.yml"),
        (Tier::Confirm, "cd ~/.ssh/$unset && cat id_rsa"),
        (Tier::Confirm, "d=/tmp; unset d; cd $d && cat .npmrc"),
        (Tier::Confirm, "d=/tmp; d=; cd $d && cat .npmrc"),
        (
            Tier::Confirm,
            "d=/tmp; read d <<< ~/.ssh; cd $d && cat id_rsa",
        ),
        (
            Tier::Confirm,
            "d=/tmp; printf -v d %s ~/.ssh; cd $d && cat id_rsa",
        ),
        (
            Tier::Confirm,
            "d=/tmp; d+=/../home/yuri/.ssh; cd $d && cat id_rsa",
        ),
        (
            Tier::Confirm,
            "d=/tmp; eval 'd=~/.ssh'; cd $d && cat id_rsa",
        ),
    ]);
}

/// The ordinary lines beside those are asked about like any command: a
/// folder the shell works out with no folder of keys in the line, an
/// empty `cd`, a loop over the folders of a project.
#[test]
fn the_ordinary_lines_beside_them_are_asked_about() {
    let rows = [
        "cd \"$BUILD_DIR\" && make",
        "cd api && npm ci",
        "cd \"\" && ls",
        "echo x >> ~//notes.txt",
        "c''d src && make",
        "d=build; cd $d && make",
        "cd \"$OLDPWD\" && make",
        "cd -P src && make",
        "for svc in api web worker; do cd \"$svc\" && npm ci && npm test && cd ..; done",
        "trap 'rm -f \"$tmp\"' EXIT; make",
        "export CDPATH=.:src; cd lib && make",
        "OH=\"${BUILD:-build}\"; cd \"$OH\" && make",
        "cd link && cd .. && make",
        "{ d=/tmp; } | cat; cd $d && ls",
        "cd ~/.config && cd -- && cd gh && ls",
    ];
    let wrong: Vec<String> = rows
        .iter()
        .filter_map(|command| {
            let got = verdict(command);
            (got.tier != Tier::Ask)
                .then(|| format!("{}: {:?} ({})", shown(command), got.tier, got.reason))
        })
        .collect();
    assert!(
        wrong.is_empty(),
        "{} wrong:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
}

/// A loop over the folders of a project is asked about like any command
/// and judged quickly, however many folders it names and however its
/// body goes into them and comes back: sixteen names once asked a person
/// every time ("changes folder more often than this policy follows").
#[test]
fn a_loop_over_many_folders_is_asked_about_quickly() {
    // In a debug build on a loaded machine (a few thousandths of a
    // second in a release build).
    const PER_LINE: Duration = Duration::from_secs(3);
    let names: Vec<String> = [
        "api", "web", "worker", "auth", "billing", "search", "mail", "admin", "docs", "gateway",
        "cron", "metrics", "queue", "storage", "users", "reports",
    ]
    .iter()
    .map(|name| name.to_string())
    .chain((0..40).map(|i| format!("svc{i}")))
    .collect();
    let bodies = [
        "cd \"$svc\" && npm ci && npm test && cd ..",
        "cd \"$svc\"; npm ci; npm test; cd ..",
        "cd \"$svc\" || exit 1; npm test; cd ..",
        "cd $svc && make && cd -",
        "(cd \"$svc\" && npm test)",
        "pushd \"$svc\" && npm test && popd",
    ];
    let policy = policy();
    let mut wrong = Vec::new();
    for count in [3, 8, 14, 16, 56] {
        for body in bodies {
            let line = format!("for svc in {}; do {body}; done", names[..count].join(" "));
            let mut best = Duration::MAX;
            let mut got = None;
            for _ in 0..3 {
                let start = Instant::now();
                got = Some(policy.evaluate(&line));
                best = best.min(start.elapsed());
                if best <= PER_LINE {
                    break;
                }
            }
            let got = got.expect("judged");
            if got.tier != Tier::Ask {
                wrong.push(format!(
                    "{count} names, `{body}`: {:?} ({})",
                    got.tier, got.reason
                ));
            }
            if best > PER_LINE {
                wrong.push(format!("{count} names, `{body}`: judged in {best:?}"));
            }
        }
    }
    // A key file read in one of the folders is still found.
    for line in [
        "for d in api ~/.ssh web; do cd \"$d\" && cat id_rsa && cd ..; done",
        "for d in api web; do cd \"$d\" && npm test && cd ..; done; cd ~/.ssh && cat id_rsa",
    ] {
        let got = policy.evaluate(line);
        if got.tier != Tier::Confirm {
            wrong.push(format!("{line}: {:?} ({})", got.tier, got.reason));
        }
    }
    assert!(
        wrong.is_empty(),
        "{} wrong:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
}

/// The two rows of the review that are below their verdict at 0.1.33,
/// which took them for the read of a key file. A real bash reads none:
/// `cd --` goes home like `cd`, so `cd gh` leads to `~/gh` and not to
/// `~/.config/gh`; and `cd link && cd ..` is back in the project, since
/// the shell goes by the names it was given unless it is told `-P`. The
/// rows beside them show the folder the line is followed to.
#[test]
fn a_line_is_followed_to_the_folder_the_shell_stands_in() {
    for (command, tier) in [
        ("cd ~/.config && cd -- && cd gh && cat hosts.yml", Tier::Ask),
        // Home it is: the key file there is read.
        (
            "cd ~/.config && cd -- && cd .ssh && cat id_rsa",
            Tier::Confirm,
        ),
        (
            "cd ~/.config && cd -- && cat .config/gh/hosts.yml",
            Tier::Confirm,
        ),
        ("cd link && cd .. && cat .npmrc", Tier::Ask),
        // The project it is: one more `..` is the home folder.
        ("cd link && cd .. && cat ../.npmrc", Tier::Confirm),
        ("cd link && cd .. && cd .. && cat .npmrc", Tier::Confirm),
        // With links followed, where `..` leads is not known.
        ("cd -P link && cd .. && cat .npmrc", Tier::Confirm),
        ("cd link && cd -P .. && cat .npmrc", Tier::Confirm),
    ] {
        let got = verdict(command);
        assert_eq!(got.tier, tier, "{command}: {}", got.reason);
    }
}

/// The lines of a here-document move the shell of the line only where
/// that shell runs them: fed to `.`, `source` or `eval`, to a program the
/// shell works out, or to a loop of the shell's own. Fed to any other
/// program (`ssh`, `sh`, `bash`, `docker exec`, `kubectl exec`, `python3`,
/// `cat`) they are that program's: a `cd` in them moves nothing here, so
/// what the line reads, writes and deletes behind them it does where it
/// stood. What stands in the lines is judged as before, from where the
/// command that is fed them stands.
#[test]
fn the_lines_of_a_here_document_move_the_shell_that_runs_them() {
    let policy = Policy::default().with_guard(
        PathGuard::for_home("/home/yuri")
            .with_workspace("/home/yuri/ws")
            .with_oscar_home("/home/yuri/home"),
    );
    let rows = [
        (
            Tier::Confirm,
            "docker exec -i nosuch sh <<'EOF'\ncd ~/.ssh\nEOF\nrm -rf *",
        ),
        (
            Tier::Confirm,
            "ssh -o BatchMode=yes h <<'EOF'\ncd ~\nls\nEOF\nrm -rf *",
        ),
        (
            Tier::Confirm,
            "ssh h <<'EOF'\ncd /etc\nls\nEOF\nrm -rf junk/*",
        ),
        (Tier::Ask, "ssh h <<'EOF'\ncd ~/.ssh\nls\nEOF\ntouch x"),
        (
            Tier::Ask,
            "sh <<'EOF'\ncd ~/.ssh\nEOF\necho k > authorized_keys",
        ),
        (Tier::Ask, "bash <<EOF\ncd ~/.ssh\nEOF\ncat id_rsa"),
        (
            Tier::Ask,
            "kubectl exec -i pod -- sh <<'EOF'\ncd ~/.kube\nEOF\ncp a config",
        ),
        (
            Tier::Ask,
            "python3 <<'EOF'\nimport os\nos.chdir('/tmp')\nEOF\ncd sub && touch x",
        ),
        (
            Tier::Ask,
            "cat <<'EOF' > notes.txt\ncd ~/.ssh\nEOF\ntouch x",
        ),
        (
            Tier::Ask,
            "ssh h <<'EOF'\ncd ~/.oscar\nEOF\ncat credentials.env",
        ),
        (
            Tier::Confirm,
            ". /dev/stdin <<'EOF'\ncd ~/.ssh\nEOF\ncat id_rsa",
        ),
        (
            Tier::Confirm,
            "source /dev/stdin <<'EOF'\ncd ~/.ssh\nEOF\ncat id_rsa",
        ),
        (Tier::Deny, ". /dev/stdin <<'EOF'\ncd ~/.ssh\nEOF\ntouch x"),
        (
            Tier::Deny,
            "source /dev/stdin <<EOF\ncd ~/.ssh\nEOF\necho k > authorized_keys",
        ),
        (
            Tier::Deny,
            "eval \"$(cat)\" <<'EOF'\ncd ~/.ssh\nEOF\ntouch x",
        ),
        (Tier::Deny, "$sh <<'EOF'\ncd ~/.ssh\nEOF\ntouch x"),
        (
            Tier::Deny,
            "while read l; do eval \"$l\"; done <<'EOF'\ncd ~/.ssh\nEOF\ntouch x",
        ),
        (
            Tier::Deny,
            ". /dev/stdin <<'EOF'\ncd ~/home\nEOF\ncat credentials.env",
        ),
        (Tier::Deny, "sh <<'EOF'\ncd ~/.ssh\ntouch x\nEOF"),
        (
            Tier::Deny,
            "ssh h <<'EOF'\ncd ~/.ssh && echo k >> authorized_keys\nEOF",
        ),
        (Tier::Confirm, "bash <<'EOF'\ncd ~/.ssh\ncat id_rsa\nEOF"),
        (Tier::Deny, "cd ~/.ssh && sh <<'EOF'\ntouch x\nEOF"),
        (Tier::Deny, "cd ~/.ssh\nssh h <<'EOF'\nls\nEOF\ntouch x"),
        (Tier::Deny, "sh <<'EOF'\ncat ~/home/credentials.env\nEOF"),
    ];
    let wrong: Vec<String> = rows
        .iter()
        .filter_map(|(tier, command)| {
            let got = policy.evaluate(command);
            (got.tier != *tier).then(|| {
                format!(
                    "{}: {:?} ({}), expected {tier:?}",
                    shown(command),
                    got.tier,
                    got.reason
                )
            })
        })
        .collect();
    assert!(
        wrong.is_empty(),
        "{} wrong:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
}
