/*
 *  yosys -- Yosys Open SYnthesis Suite
 *
 *  Copyright (C) 2012  Claire Xenia Wolf <claire@yosyshq.com>
 *
 *  Permission to use, copy, modify, and/or distribute this software for any
 *  purpose with or without fee is hereby granted, provided that the above
 *  copyright notice and this permission notice appear in all copies.
 *
 *  THE SOFTWARE IS PROVIDED "AS IS" AND THE AUTHOR DISCLAIMS ALL WARRANTIES
 *  WITH REGARD TO THIS SOFTWARE INCLUDING ALL IMPLIED WARRANTIES OF
 *  MERCHANTABILITY AND FITNESS. IN NO EVENT SHALL THE AUTHOR BE LIABLE FOR
 *  ANY SPECIAL, DIRECT, INDIRECT, OR CONSEQUENTIAL DAMAGES OR ANY DAMAGES
 *  WHATSOEVER RESULTING FROM LOSS OF USE, DATA OR PROFITS, WHETHER IN AN
 *  ACTION OF CONTRACT, NEGLIGENCE OR OTHER TORTIOUS ACTION, ARISING OUT OF
 *  OR IN CONNECTION WITH THE USE OR PERFORMANCE OF THIS SOFTWARE.
 *
 */


// Taken from Yosys techlibs/fabulous (ISC licence) as of 49ecb1ac1, the last
// revision before Yosys stopped shipping FABulous primitives and maps.

module \$__REGFILE_AA_ #(parameter PORT_W_USED = 1, PORT_A_USED = 1, PORT_B_USED = 1) (
    input CLK_CLK,
    input PORT_W_CLK, PORT_A_CLK, PORT_B_CLK,
    input PORT_W_WR_EN,
    input [4:0] PORT_W_ADDR, PORT_A_ADDR, PORT_B_ADDR,
    input [3:0] PORT_W_WR_DATA,
    output [3:0] PORT_A_RD_DATA, PORT_B_RD_DATA
);
RegFile_32x4 #(
    .AD_reg(1'b0),
    .BD_reg(1'b0)
) _TECHMAP_REPLACE_ (
    .D0(PORT_W_WR_DATA[0]), .D1(PORT_W_WR_DATA[1]), .D2(PORT_W_WR_DATA[2]), .D3(PORT_W_WR_DATA[3]),
    .W_ADR0(PORT_W_ADDR[0]), .W_ADR1(PORT_W_ADDR[1]), .W_ADR2(PORT_W_ADDR[2]), .W_ADR3(PORT_W_ADDR[3]), .W_ADR4(PORT_W_ADDR[4]),
    .W_en(PORT_W_WR_EN),
    .AD0(PORT_A_RD_DATA[0]), .AD1(PORT_A_RD_DATA[1]), .AD2(PORT_A_RD_DATA[2]), .AD3(PORT_A_RD_DATA[3]),
    .A_ADR0(PORT_A_ADDR[0]), .A_ADR1(PORT_A_ADDR[1]), .A_ADR2(PORT_A_ADDR[2]), .A_ADR3(PORT_A_ADDR[3]), .A_ADR4(PORT_A_ADDR[4]),
    .BD0(PORT_B_RD_DATA[0]), .BD1(PORT_B_RD_DATA[1]), .BD2(PORT_B_RD_DATA[2]), .BD3(PORT_B_RD_DATA[3]),
    .B_ADR0(PORT_B_ADDR[0]), .B_ADR1(PORT_B_ADDR[1]), .B_ADR2(PORT_B_ADDR[2]), .B_ADR3(PORT_B_ADDR[3]), .B_ADR4(PORT_B_ADDR[4]),
    .CLK(CLK_CLK)
);
endmodule

module \$__REGFILE_SA_ #(parameter PORT_W_USED = 1, PORT_A_USED = 1, PORT_B_USED = 1) (
    input CLK_CLK,
    input PORT_W_CLK, PORT_A_CLK, PORT_B_CLK,
    input PORT_W_WR_EN,
    input [4:0] PORT_W_ADDR, PORT_A_ADDR, PORT_B_ADDR,
    input [3:0] PORT_W_WR_DATA,
    output [3:0] PORT_A_RD_DATA, PORT_B_RD_DATA
);
RegFile_32x4 #(
    .AD_reg(1'b1),
    .BD_reg(1'b0)
) _TECHMAP_REPLACE_ (
    .D0(PORT_W_WR_DATA[0]), .D1(PORT_W_WR_DATA[1]), .D2(PORT_W_WR_DATA[2]), .D3(PORT_W_WR_DATA[3]),
    .W_ADR0(PORT_W_ADDR[0]), .W_ADR1(PORT_W_ADDR[1]), .W_ADR2(PORT_W_ADDR[2]), .W_ADR3(PORT_W_ADDR[3]), .W_ADR4(PORT_W_ADDR[4]),
    .W_en(PORT_W_WR_EN),
    .AD0(PORT_A_RD_DATA[0]), .AD1(PORT_A_RD_DATA[1]), .AD2(PORT_A_RD_DATA[2]), .AD3(PORT_A_RD_DATA[3]),
    .A_ADR0(PORT_A_ADDR[0]), .A_ADR1(PORT_A_ADDR[1]), .A_ADR2(PORT_A_ADDR[2]), .A_ADR3(PORT_A_ADDR[3]), .A_ADR4(PORT_A_ADDR[4]),
    .BD0(PORT_B_RD_DATA[0]), .BD1(PORT_B_RD_DATA[1]), .BD2(PORT_B_RD_DATA[2]), .BD3(PORT_B_RD_DATA[3]),
    .B_ADR0(PORT_B_ADDR[0]), .B_ADR1(PORT_B_ADDR[1]), .B_ADR2(PORT_B_ADDR[2]), .B_ADR3(PORT_B_ADDR[3]), .B_ADR4(PORT_B_ADDR[4]),
    .CLK(CLK_CLK)
);
endmodule

module \$__REGFILE_SS_ #(parameter PORT_W_USED = 1, PORT_A_USED = 1, PORT_B_USED = 1) (
    input CLK_CLK,
    input PORT_W_CLK, PORT_A_CLK, PORT_B_CLK,
    input PORT_W_WR_EN,
    input [4:0] PORT_W_ADDR, PORT_A_ADDR, PORT_B_ADDR,
    input [3:0] PORT_W_WR_DATA,
    output [3:0] PORT_A_RD_DATA, PORT_B_RD_DATA
);
RegFile_32x4 #(
    .AD_reg(1'b1),
    .BD_reg(1'b1)
) _TECHMAP_REPLACE_ (
    .D0(PORT_W_WR_DATA[0]), .D1(PORT_W_WR_DATA[1]), .D2(PORT_W_WR_DATA[2]), .D3(PORT_W_WR_DATA[3]),
    .W_ADR0(PORT_W_ADDR[0]), .W_ADR1(PORT_W_ADDR[1]), .W_ADR2(PORT_W_ADDR[2]), .W_ADR3(PORT_W_ADDR[3]), .W_ADR4(PORT_W_ADDR[4]),
    .W_en(PORT_W_WR_EN),
    .AD0(PORT_A_RD_DATA[0]), .AD1(PORT_A_RD_DATA[1]), .AD2(PORT_A_RD_DATA[2]), .AD3(PORT_A_RD_DATA[3]),
    .A_ADR0(PORT_A_ADDR[0]), .A_ADR1(PORT_A_ADDR[1]), .A_ADR2(PORT_A_ADDR[2]), .A_ADR3(PORT_A_ADDR[3]), .A_ADR4(PORT_A_ADDR[4]),
    .BD0(PORT_B_RD_DATA[0]), .BD1(PORT_B_RD_DATA[1]), .BD2(PORT_B_RD_DATA[2]), .BD3(PORT_B_RD_DATA[3]),
    .B_ADR0(PORT_B_ADDR[0]), .B_ADR1(PORT_B_ADDR[1]), .B_ADR2(PORT_B_ADDR[2]), .B_ADR3(PORT_B_ADDR[3]), .B_ADR4(PORT_B_ADDR[4]),
    .CLK(CLK_CLK)
);
endmodule
