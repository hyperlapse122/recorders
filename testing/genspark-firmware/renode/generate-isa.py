"""Generate the pi32v2 decoder table and instruction semantics of the Renode CPU.

The input is isa/pi32v2.toml of https://github.com/jvitkauskas/pi32v2-isa (CC0-1.0).
isa-table.txt and isa-exec.txt come from commit 3608ed19bc21324f8ecfe79cc0018d05e43d9563.
A form without a rule here stays in the table and stops the CPU when it is reached.
"""

import pathlib, re, sys, tomllib


class Isa:
    def __init__(s, path):
        s.I = tomllib.load(open(path, "rb"))["insn"]
        for i in s.I:
            e = "".join(i["encoding"])
            i["n"] = len(e) // 8
            i["mask"] = int("".join("1" if c in "01" else "0" for c in e), 2)
            i["match"] = int("".join("1" if c == "1" else "0" for c in e), 2)
            i["pos"] = {}
            for k, c in enumerate(e):
                if c not in "01-":
                    i["pos"].setdefault(c, []).append(len(e) - 1 - k)


N = "abcdefgh"
CMP = {"==": "==", "!=": "!=", "<": "<", ">": ">", "<=": "<=", ">=": ">="}


def kind(i, f):
    d = i["fields"][f]
    return d if isinstance(d, str) else d["kind"]


class No(Exception):
    pass


def sem(i):
    s = i["syntax"].split("  #")[0].strip()
    F = list(i.get("fields", {}))
    g = i["group"]
    d = i["id"]

    def raw(f):
        return "i." + N[F.index(f)]

    def isr(f):
        return kind(i, f) in ("gpr", "gpr_lo", "gpr_hi")

    def isp(f):
        return kind(i, f) == "pair"

    def rd(f):
        k = kind(i, f)
        return "R[%s]" % raw(f) if isr(f) else "P(%s)" % raw(f) if isp(f) else "(uint)" + raw(f)

    def wr(f, e):
        return ("R[%s] = %s;" % (raw(f), e)) if isr(f) else "WP(%s, %s);" % (raw(f), e)

    def M(p):
        return re.fullmatch(p, s)

    V = r"\{(\w)\}"
    # --- control flow
    if d in ("nop", "csync", "ssync", "trigger"):
        return ""
    if d == "lockset":
        return "if(!sharedLock.Take(CoreNumber)) pc = cur;"
    if d == "lockclr":
        return "sharedLock.Drop(CoreNumber);"
    if d == "idle":
        return "idle = true;"
    if d == "rts":
        return "Jump(SR[3]);"
    if d == "rti":
        return "Rti();"
    if d == "rte":
        return "Jump(SR[1]);"
    if d == "rtx":
        return "Jump(SR[2]);"
    if d == "cli":
        return "SR[11] &= ~0x200u;"
    if d == "sti":
        return "SR[11] |= 0x200u; shadow = true;"
    if d == "cli.r":
        return "R[i.a] = SR[11]; SR[11] &= ~0x200u;"
    if d == "sti.r":
        return "SR[11] = (SR[11] & ~0x200u) | (R[i.a] & 0x200u); shadow = true;"
    if d == "swi" or s.startswith("swi "):
        return "Swi(%s);" % raw(F[0])
    if d == "testset.b":
        return "var t = Rd8(R[i.a]); Wr8(R[i.a], 0xFF); SR[5] = (SR[5] & ~15u) | (t & 15u);"
    if d == "call.r":
        return "Call(R[i.a]);"
    if d == "goto.r":
        return "Jump(R[i.a]);"
    if d in ("tbb", "tbh"):
        return "Jump(next + 2u * Rd%s(next + R[i.a]));" % ("8" if d == "tbb" else "16")
    if d in ("copex.ppi", "copex.ppi.p"):
        return "WP(i.a, Copex(P(i.b), (uint)i.c & 31));"
    if d == "rep":
        return "Rep(next, next + (uint)%s, R[%s], %s);" % (raw("n"), raw("r"), raw("r"))
    if d == "rep.i":
        return "Rep(next, next + (uint)%s, (uint)%s, -1);" % (raw("b"), raw("n"))
    if d == "dbnz.r":
        return "if(--R[%s] != 0) Jump(next + (uint)%s);" % (raw("r"), raw("n"))
    if g == "branches":
        if q := M(r"(goto|call) \{(\w)\}"):
            return "%s(next + (uint)%s);" % ({"goto": "Jump", "call": "Call"}[q[1]], raw(q[2]))
        q = re.fullmatch(r"(if|ifs|iff) \((.*)\) (goto \{(\w)\}|\{\{)", s)
        if q:
            c = q[2]
            u = None
            if x := re.fullmatch(r"\((\{\w\}) & (\{\w\})\) ([!=]=) 0", c):
                cond = "(%s & %s) %s 0" % (rd(x[1][1]), rd(x[2][1]), x[3])
            elif x := re.fullmatch(r"(\{\w\}) (u?)([<>=!]+) (\{\w\}|0)", c):
                a = rd(x[1][1])
                b = "0u" if x[4] == "0" else rd(x[4][1])
                op = x[3]
                if q[1] == "if":
                    cond = "%s %s %s" % (a, op, b)
                elif q[1] == "ifs":
                    cond = "(int)%s %s (int)%s" % (a, op, b)
                else:
                    if op == "!=":
                        raise No
                    if x[2] and op == "==":
                        cond = "!(F(%s) < F(%s)) && !(F(%s) > F(%s))" % (a, b, a, b)
                    else:
                        cond = "F(%s) %s F(%s)" % (a, op, b)
                        if x[2]:
                            cond = "!(F(%s) %s F(%s))" % (
                                a,
                                {"<": ">=", ">": "<=", "<=": ">", ">=": "<"}[op],
                                b,
                            )
            else:
                raise No
            if q[4]:
                return "if(%s) Jump(next + (uint)%s);" % (cond, raw(q[4]))
            return "If(%s, %s, %s);" % (cond, raw("t"), raw("e"))
        q = re.fullmatch(r"if(\w\w) goto \{(\w)\}", s)
        if q:
            return 'if(Cond("%s")) Jump(next + (uint)%s);' % (q[1], raw(q[2]))
        raise No
    # --- moves/constants
    if d == "mov.r_sr":
        return (
            "R[%s] = ReadSr(%s);" % (raw(F[0]), raw(F[1]))
            if isr(F[0])
            else "R[%s] = ReadSr(%s);" % (raw(F[1]), raw(F[0]))
        )
    if d in ("mov.sr_r", "li.sr_u32"):
        a, b = re.fullmatch(V + r" = " + V, s).groups()
        return "WriteSr(%s, %s);" % (raw(a), rd(b))
    if q := re.fullmatch(r"mov\.(sp|usp|ssp)_(sp|usp|ssp)n?", d):
        return "SR[%d] = SR[%d];" % tuple({"usp": 12, "ssp": 13, "sp": 14}[q[k]] for k in (1, 2))
    if q := M(r"sp = " + V):
        return "SR[14] = %s;" % rd(q[1])
    if q := M(V + r" = 0"):
        return wr(q[1], "0")
    if q := M(V + r" = " + V):
        return wr(q[1], rd(q[2]))
    # --- sp arithmetic
    if q := M(r"sp \+= " + V):
        return "SR[14] += %s;" % rd(q[1])
    if q := M(V + r" = sp \+ " + V):
        return wr(q[1], "SR[14] + " + rd(q[2]))
    # --- stack
    if g == "stack":

        def regs(f):
            k = kind(i, f)
            return "Rl4(%s)" % raw(f) if k == "rlist4" else "(uint)" + raw(f)

        q = re.fullmatch(r"\[--sp\] = (.*)", s)
        if q:
            b = q[1]
            if b == "rets":
                return "Push(SR[3]);"
            if x := re.fullmatch(r"\{\{rets, \{(\w)\}\}\}", b):
                return "Push(SR[3]); PushMask(%s);" % regs(x[1])
            if x := re.fullmatch(r"\{\{\{(\w)\}\}\}", b):
                f = x[1]
                k = kind(i, f)
                if k == "srmask":
                    return "PushSr((uint)%s);" % raw(f)
                fd = i["fields"][f]
                lead = fd.get("lead") if isinstance(fd, dict) else None
                return ("Push(SR[3]); " if lead == "rets" else "") + "PushMask(%s);" % regs(f)
            raise No
        q = re.fullmatch(r"(.*) = \[sp\+\+\]", s)
        if q:
            b = q[1]
            if b == "pc":
                return "Jump(Pop());"
            if b == "rets":
                return "SR[3] = Pop() & 0x07fffffe;"
            if x := re.fullmatch(r"\{\{(pc|rets), \{(\w)\}\}\}", b):
                return "PopMask(%s); %s" % (
                    regs(x[2]),
                    "Jump(Pop());" if x[1] == "pc" else "SR[3] = Pop() & 0x07fffffe;",
                )
            if x := re.fullmatch(r"\{\{\{(\w)\}\}\}", b):
                f = x[1]
                k = kind(i, f)
                if k == "srmask":
                    return "PopSr((uint)%s);" % raw(f)
                fd = i["fields"][f]
                lead = fd.get("lead") if isinstance(fd, dict) else None
                return (
                    "PopMask(%s);" % regs(f)
                    + {"rets": " SR[3] = Pop() & 0x07fffffe;", "pc": " Jump(Pop());", None: ""}[lead]
                )
            raise No
        r = raw("r")
        n = raw("n")
        st = d.startswith("stm")
        x = re.fullmatch(r"(?:ldm|stm)\.(pre|post)([12])", d)
        if not x:
            raise No
        f = "Multi(%s, (uint)%s, %s, %s, %s);" % (
            r,
            n,
            "true" if st else "false",
            "true" if x[1] == "pre" else "false",
            "true" if x[2] == "2" else "false",
        )
        return f
    # --- memory
    SZ = {"": ("32", 4), "h": ("16", 2), "b": ("8", 1), "d": ("64", 8)}
    if g == "memory":

        def ext(z, e, sg):
            return (
                "(uint)(sbyte)" + e
                if z == "b" and sg == "s"
                else "(uint)(short)" + e
                if z == "h" and sg == "s"
                else e
            )

        ad = r"\[(.*?)\]"
        q = re.fullmatch(r"\{(\w)\} = ([hbd]?)" + ad + r"(?: \(([us])\))?", s)
        w = False
        if not q:
            q = re.fullmatch(r"([hbd]?)" + ad + r" = \{(\w)\}", s)
            w = True
        if q:
            z, a, v, sg = (q[1], q[2], q[3], None) if w else (q[2], q[3], q[1], q[4])
            bits, _ = SZ[z]
            post = ""
            pre = ""
            base = None
            # normalise both layouts "[b++=n] = d" and "[++r=n] = s"
            if x := re.fullmatch(r"\{(\w)\}\+\{(\w)\}(?:<<(\d))?", a):
                ea = "%s + %s" % (rd(x[1]), "(%s << %s)" % (rd(x[2]), x[3]) if x[3] else rd(x[2]))
            elif x := re.fullmatch(r"sp\{\+(\w)\}", a):
                ea = "SR[14] + " + rd(x[1])
            elif x := re.fullmatch(r"\{(\w)\}\+\+=\{(\w)\}", a):
                base = x[1]
                ea = rd(base)
                post = "%s = ea + inc;" % rd(base)
                pre = "var inc = %s; " % rd(x[2])
            elif x := re.fullmatch(r"\+\+\{(\w)\}=\{(\w)\}", a):
                base = x[1]
                ea = "%s + %s" % (rd(base), rd(x[2]))
                post = "%s = ea;" % rd(base)
            elif x := re.fullmatch(r"\{(\w)\}", a):
                ea = rd(x[1])
            else:
                raise No
            if w:
                return pre + "var ea = %s; var v = %s; Wr%s(ea, %s); %s" % (
                    ea,
                    rd(v),
                    bits,
                    {"h": "(ushort)v", "b": "(byte)v"}.get(z, "v"),
                    post,
                )
            return pre + "var ea = %s; var v = %s; %s %s" % (
                ea,
                ext(z, "Rd%s(ea)" % bits, sg),
                post,
                wr(v, "v"),
            )
        q = re.fullmatch(r"\[\{(\w)\}\+\{(\w)\}\] (\S+)= (.*)", s)
        if q or (q := re.fullmatch(r"\[\{(\w)\}\+\{(\w)\}\]() = (\{\w\})", s)):
            op = q[3]
            b = q[4]
            p = "var ea = %s + %s; " % (rd(q[1]), rd(q[2]))
            if x := re.fullmatch(r"\{(\w)\}", b):
                v = rd(x[1])
            elif x := re.fullmatch(r"~\{(\w)\}", b):
                v = "~" + rd(x[1])
            elif x := re.fullmatch(r"1 << \{(\w)\}", b):
                v = "Bit(%s)" % rd(x[1])
            elif x := re.fullmatch(r"~\(1 << \{(\w)\}\)", b):
                v = "~Bit(%s)" % rd(x[1])
            else:
                raise No
            if op in ("+", "-", "&", "|", "^"):
                return p + "Wr32(ea, Rd32(ea) %s %s);" % (op, v)
            if op in ("<<", ">>", ">>>"):
                return p + "Wr32(ea, %s(Rd32(ea), %s, false));" % (
                    {"<<": "Lsl", ">>": "Lsr", ">>>": "Asr"}[op],
                    v,
                )
        raise No
    # --- memory multiply
    if ".mem" in d:
        neg = d.startswith("msub")
        acc = not d.startswith("mul")
        sg = "(s)" in s
        q = re.fullmatch(
            r"\{(\w)\} [+-]?= ?([hb]?)\[\{(\w)\} \+\+= \{(\w)\}\]\*(?:([hb]?)\[\{(\w)\} \+\+= \{(\w)\}\]|\{(\w)\})\s+\((\w)\)",
            s,
        )
        if not q:
            raise No

        def ld(z, e):
            e = "Rd%s(%s)" % (SZ[z][0], e)
            e = ("(short)" if z == "h" else "(int)") + e if sg else e
            return "(%s)(%s)" % ("long" if sg else "ulong", e)

        o = "var s0 = R[%s]; var acc = P(%s); " % (raw(q[3]), raw(q[1]))
        x = ld(q[2], "s0")
        o += "var i0 = %s; " % rd(q[4])
        if q[6]:
            o += "var s1 = R[%s]; var i1 = %s; " % (raw(q[6]), rd(q[7]))
            y = ld(q[5], "s1")
        else:
            y = "(%s)(%sR[%s])" % ("long" if sg else "ulong", "(int)" if sg else "", raw(q[8]))
        o += "var m = (ulong)((%s) * (%s)); " % (x, y)
        if q[6]:
            o += "R[%s] = s1 + i1; " % raw(q[6])
        o += "R[%s] = s0 + i0; " % raw(q[3])
        return o + "WP(%s, %s);" % (
            raw(q[1]),
            "MacC(acc, m, %s)" % ("true" if neg else "false") if acc else "m",
        )
    # --- float
    if g == "fpu":
        if q := M(V + r" = " + V + r" ([+\-*/]) " + V + r" \(f\)"):
            return wr(q[1], "U(F(%s) %s F(%s))" % (rd(q[2]), q[3], rd(q[4])))
        if q := M(V + r" ([+-])= " + V + r" \* " + V + r" \(f\)"):
            return wr(
                q[1],
                "U(Fma(F(%s), F(%s), F(%s), %s))"
                % (rd(q[3]), rd(q[4]), rd(q[1]), "true" if q[2] == "-" else "false"),
            )
        if q := M(V + r" = ([iu])tof\(" + V + r"\)"):
            return wr(q[1], "U((float)%s%s)" % ("(int)" if q[2] == "i" else "", rd(q[3])))
        if q := M(V + r" = fto([iu])\(" + V + r"\) \((\w+)\)"):
            return wr(q[1], 'Fto%s(%s, "%s")' % (q[2].upper(), rd(q[3]), q[4]))
        if q := M(V + r" = f(max|min)\(" + V + ", " + V + r"\)"):
            return wr(
                q[1], "FMinMax(%s, %s, %s)" % (rd(q[3]), rd(q[4]), "true" if q[2] == "max" else "false")
            )
        raise No
    # --- pair shifts / shiftr
    if q := M(V + r" (<<|>>|>>>)= " + V):
        if isp(q[1]):
            return wr(q[1], "PShift(%s, %s, %d)" % (rd(q[1]), rd(q[3]), {"<<": 0, ">>": 1, ">>>": 2}[q[2]]))
        return wr(
            q[1],
            "NZ(%s(%s, %s, true))" % ({"<<": "Lsl", ">>": "Lsr", ">>>": "Asr"}[q[2]], rd(q[1]), rd(q[3])),
        )
    if d.startswith("shiftr.rp") and ".mode" in d:
        k = "m" if "rpi" in d else "t"
        md = "p" if "rpi" in d else "m"
        return wr("r", "ShiftR(%s, %s, %s != 0, %s)" % (rd("s"), rd(k), raw("n"), raw(md)))
    if d == "lsr.s.rpr":
        return wr("r", "ShiftSat(%s, %s)" % (rd("s"), rd("t")))
    if d == "xchg.rrr.sat":
        return wr("r", "XchgSat(%s, %s)" % (rd("s"), rd("t")))
    if d == "xchg.pr.sat":
        return wr("r", "XchgSat64(%s, %s)" % (rd("r"), rd("s")))
    # --- bit fields
    if q := M(V + r" <= insert\(" + V + r", p:\{n\}, l:\{m\}\)"):
        return wr(q[1], "NZ(Insert(%s, %s, %s, %s))" % (rd(q[1]), rd(q[2]), raw("n"), raw("m")))
    if q := M(V + r" = (u|s)extra\(" + V + r", p:\{n\}, l:\{m\}\)"):
        return wr(
            q[1],
            "NZ(Extract(%s, %s, %s, %s))"
            % (rd(q[3]), raw("n"), raw("m"), "true" if q[2] == "s" else "false"),
        )
    if q := M(V + r" = (clz|rev8|zcmp)\(" + V + r"\)"):
        return wr(q[1], "NZ(%s(%s))" % ({"clz": "Clz", "rev8": "Rev8", "zcmp": "Sgn"}[q[2]], rd(q[3])))
    if q := M(V + r" = abs\(" + V + r"\)"):
        return wr(q[1], "Abs(%s)" % rd(q[2]))
    if q := M(V + r" = (s|u)(max|min)\(" + V + ", " + V + r"\)"):
        if not isr(q[1]):
            raise No
        t = "int" if q[2] == "s" else "uint"
        return wr(q[1], "(uint)Math.%s((%s)%s, (%s)%s)" % (q[3].capitalize(), t, rd(q[4]), t, rd(q[5])))
    if d == "sat16.s.rr":
        return wr("r", "NZ((uint)Math.Clamp((int)%s, -32768, 32767))" % rd("s"))
    if d == "sat8.s.rhrh":
        return "R[i.a] = SetHalf(R[i.a], i.b, NZ((uint)Math.Clamp((int)(short)(R[i.c] >> (16 * i.d)), -128, 127)));"
    if d == "unpackb.s.pr":
        return "var v = R[i.b]; WP(i.a, (ulong)(ushort)(sbyte)v | (ulong)(ushort)(sbyte)(v >> 8) << 16 | (ulong)(ushort)(sbyte)(v >> 16) << 32 | (ulong)(ushort)(sbyte)(v >> 24) << 48);"
    if d in ("mul2.prhrhrhrhe", "mul2.prhrhrhrhe.p"):
        return (
            "WP(%s, Mul2(R[%s] >> (16 * %s), R[%s] >> (16 * %s), R[%s] >> (16 * %s), R[%s] >> (16 * %s), %s));"
            % (
                raw("r"),
                raw("s"),
                raw("n"),
                raw("t"),
                raw("p"),
                raw("s"),
                raw("m"),
                raw("t"),
                raw("q"),
                raw("i"),
            )
        )
    if q := M(V + r" = " + V + r"\.(l|b0) \((u|s)\)"):
        t = {"lu": "(ushort)", "ls": "(uint)(short)", "bu": "(byte)", "bs": "(uint)(sbyte)"}[q[3][0] + q[4]]
        return wr(q[1], "NZ(%s%s)" % (t, rd(q[2])))
    # --- integer three operand
    if q := M(V + r" = " + V + r" ([+-]) " + V + r"( \+ c| - !c)?"):
        if not isr(q[1]):
            raise No
        c = "(SR[5] >> 1) & 1" if q[5] else ("0" if q[3] == "+" else "1")
        y = rd(q[4])
        y = "~(%s)" % y if q[3] == "-" else y
        return wr(q[1], "AddF(%s, %s, %s)" % (rd(q[2]), y, c))
    if q := M(V + r" \+= " + V):
        if not isr(q[1]):
            raise No
        return wr(q[1], "AddF(%s, %s, 0)" % (rd(q[1]), rd(q[2])))
    if q := M(V + r" ([+-])= " + V + r" \* " + V + r" \((s|u)\)"):
        if not isp(q[1]):
            raise No
        mm = "(ulong)((long)(int)%s * (int)%s)" if q[5] == "s" else "((ulong)%s * %s)"
        return wr(
            q[1],
            "MacC(%s, %s, %s)" % (rd(q[1]), mm % (rd(q[3]), rd(q[4])), "true" if q[2] == "-" else "false"),
        )
    if q := M(V + r" = " + V + r" \* " + V + r"(?: \((s|u)\))?"):
        if isp(q[1]) and q[4]:
            return wr(
                q[1],
                ("(ulong)((long)(int)%s * (int)%s)" if q[4] == "s" else "((ulong)%s * %s)")
                % (rd(q[2]), rd(q[3])),
            )
        if isr(q[1]) and not q[4]:
            return wr(q[1], "NZ(%s * %s)" % (rd(q[2]), rd(q[3])))
        raise No
    if q := M(V + r" \*= " + V):
        return wr(q[1], "NZ(%s * %s)" % (rd(q[1]), rd(q[2])))
    if q := M(V + r" = " + V + r" / " + V + r" \((s|u)\)"):
        if isp(q[1]):
            return wr(q[1], "Div64%s(%s, %s)" % (q[4].upper(), rd(q[2]), rd(q[3])))
        return wr(q[1], "Div%s(%s, %s)" % (q[4].upper(), rd(q[2]), rd(q[3])))
    if q := M(V + r" = " + V + r" (&|\||\^) (~?)(\{\w\}|\(1 << \{\w\}\))"):
        if not isr(q[1]):
            raise No
        y = q[5]
        v = rd(y[1]) if y[0] == "{" else "Bit(%s)" % rd(y[-3])
        return wr(q[1], "NZ(%s %s %s%s)" % (rd(q[2]), q[3], q[4], v))
    if q := M(V + r" (&|\||\^)= " + V):
        return wr(q[1], "NZ(%s %s %s)" % (rd(q[1]), q[2], rd(q[3])))
    if q := M(V + r" = ~" + V):
        return wr(q[1], "NZ(~%s)" % rd(q[2]))
    if q := M(V + r" = " + V + r" (<<|>>|>>>|<<<|<>) " + V):
        if not isr(q[1]) or not isr(q[2]):
            raise No
        f = {
            "<<": "Lsl(%s, %s, true)",
            ">>": "Lsr(%s, %s, true)",
            ">>>": "Asr(%s, %s, true)",
            "<<<": "LslSat(%s, %s)",
            "<>": "Ror(%s, %s)",
        }[q[3]]
        return wr(q[1], "NZ(%s)" % (f % (rd(q[2]), rd(q[4]))))
    if q := M(V + r" <<<= " + V):
        if not isr(q[1]):
            raise No
        return wr(q[1], "NZ(LslSat(%s, %s))" % (rd(q[1]), rd(q[2])))
    raise No


def main():
    if len(sys.argv) != 2:
        sys.exit("usage: generate-isa.py /path/to/pi32v2.toml")
    out = pathlib.Path(__file__).resolve().parent
    table = []
    code = []
    for k, i in enumerate(Isa(sys.argv[1]).I):
        try:
            c = sem(i)
        except (No, KeyError, IndexError, TypeError, AttributeError, ValueError):
            c = None
        fl = []
        for f, d in i.get("fields", {}).items():
            d = {"kind": d} if isinstance(d, str) else d
            ps = [p for L in d.get("letters", f) for p in i["pos"][L]]
            fl.append(
                "%s:%s:%d:%d:%d"
                % (
                    {
                        "uimm": "u",
                        "simm": "s",
                        "bit": "b",
                        "invbit": "B",
                        "modimm": "M" if d.get("invert") else "m",
                        "gpr_hi": "h",
                        "pair": "p",
                    }.get(d["kind"], "r"),
                    ",".join(map(str, ps)),
                    d.get("scale", 1),
                    d.get("add", 0),
                    d.get("zero_as", -1),
                )
            )
        fg = (
            (1 if i["id"].endswith(".p") else 0)
            | (2 if c is None else 0)
            | (4 if c and c.startswith("If(") else 0)
        )
        table.append("%s %d %x %x %d %s\n" % (i["id"], i["n"], i["mask"], i["match"], fg, ";".join(fl)))
        if c is not None:
            code.append("            case %d: { %s break; } // %s\n" % (k, c.strip(), i["syntax"]))
    (out / "isa-table.txt").write_text("".join(table))
    (out / "isa-exec.txt").write_text("".join(code).replace("{  break;", "{ break;"))


if __name__ == "__main__":
    main()
