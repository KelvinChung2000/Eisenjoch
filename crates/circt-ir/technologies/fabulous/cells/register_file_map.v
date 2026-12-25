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

module \$register_file #(
	parameter [0:0] A_REG = 0, B_REG = 0
) (
	input CLK, WE,
	input [4:0] ADDR_W, ADDR_A, ADDR_B,
	input [3:0] WD,
	output [3:0] RD_A, RD_B
);
	RegFile_32x4 #(.AD_reg(A_REG), .BD_reg(B_REG)) _TECHMAP_REPLACE_ (
		.CLK(CLK), .W_en(WE),
		.D0(WD[0]), .D1(WD[1]), .D2(WD[2]), .D3(WD[3]),
		.W_ADR0(ADDR_W[0]), .W_ADR1(ADDR_W[1]), .W_ADR2(ADDR_W[2]), .W_ADR3(ADDR_W[3]), .W_ADR4(ADDR_W[4]),
		.AD0(RD_A[0]), .AD1(RD_A[1]), .AD2(RD_A[2]), .AD3(RD_A[3]),
		.A_ADR0(ADDR_A[0]), .A_ADR1(ADDR_A[1]), .A_ADR2(ADDR_A[2]), .A_ADR3(ADDR_A[3]), .A_ADR4(ADDR_A[4]),
		.BD0(RD_B[0]), .BD1(RD_B[1]), .BD2(RD_B[2]), .BD3(RD_B[3]),
		.B_ADR0(ADDR_B[0]), .B_ADR1(ADDR_B[1]), .B_ADR2(ADDR_B[2]), .B_ADR3(ADDR_B[3]), .B_ADR4(ADDR_B[4])
	);
endmodule
