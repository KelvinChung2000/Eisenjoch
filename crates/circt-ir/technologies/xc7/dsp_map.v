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

// The multiplier of 7 series, from the definition of `$__MUL25X18` in Yosys. The registers, the adders and the cascade are new.

`define DSP(PRE_ADDER_USED) \
	DSP48E1 #( \
		.ACASCREG(A_REGS), \
		.ADREG(PRE_SUM_REGS), \
		.ALUMODEREG(0), \
		.AREG(A_REGS), \
		.A_INPUT("DIRECT"), \
		.BCASCREG(B_REGS), \
		.BREG(B_REGS), \
		.B_INPUT("DIRECT"), \
		.CARRYINREG(0), \
		.CARRYINSELREG(0), \
		.CREG(C_REGS), \
		.DREG(D_REGS), \
		.INMODEREG(0), \
		.MREG(PRODUCT_REGS), \
		.OPMODEREG(0), \
		.PREG(OUTPUT_REGS), \
		.USE_DPORT(PRE_ADDER_USED), \
		.USE_MULT("MULTIPLY"), \
		.USE_SIMD("ONE48") \
	) _TECHMAP_REPLACE_ ( \
		.CLK(CLK), \
		.A({{5{A[24]}}, A}), \
		.B(B), \
		.C(C), \
		.D(D), \
		.ACIN(30'b0), \
		.BCIN(18'b0), \
		.PCIN(CASCADE_IN), \
		.PCOUT(CASCADE_OUT), \
		.P(Y), \
		.INMODE({1'b0, PRE_ADDER == "SUBTRACT", PRE_ADDER != "NONE", 2'b00}), \
		.ALUMODE(NEGATE == "PRODUCT" ? 4'b0011 : NEGATE == "ADDEND" ? 4'b0001 : 4'b0000), \
		.OPMODE({Z, 4'b0101}), \
		.CARRYIN(NEGATE == "ADDEND"), \
		.CARRYINSEL(3'b000), \
		.CEA1(EN_A1), \
		.CEA2(EN_A2), \
		.CEAD(EN_AD), \
		.CEB1(EN_B1), \
		.CEB2(EN_B2), \
		.CEC(EN_C), \
		.CED(EN_D), \
		.CEM(EN_M), \
		.CEP(EN_P), \
		.RSTA(RST_A), \
		.RSTB(RST_B), \
		.RSTC(RST_C), \
		.RSTD(RST_D), \
		.RSTM(RST_M), \
		.RSTP(RST_P) \
	);

module \$__MUL25X18 #(
	parameter A_REGS = 0,
	parameter B_REGS = 0,
	parameter C_REGS = 0,
	parameter D_REGS = 0,
	parameter PRE_SUM_REGS = 0,
	parameter PRODUCT_REGS = 0,
	parameter OUTPUT_REGS = 0,
	parameter PRE_ADDER = "NONE",
	parameter ADDEND = "NONE",
	parameter CASCADE_SHIFT = 0,
	parameter NEGATE = "NONE"
) (
	input CLK,
	input [24:0] A,
	input [17:0] B,
	input [24:0] D,
	input [47:0] C,
	input [47:0] CASCADE_IN,
	input EN_A1,
	input EN_A2,
	input EN_AD,
	input EN_B1,
	input EN_B2,
	input EN_C,
	input EN_D,
	input EN_M,
	input EN_P,
	input RST_A,
	input RST_B,
	input RST_C,
	input RST_D,
	input RST_M,
	input RST_P,
	output [47:0] Y,
	output [47:0] CASCADE_OUT
);
	localparam [2:0] Z =
		ADDEND == "C" ? 3'b011 :
		ADDEND == "OUTPUT" ? 3'b010 :
		ADDEND == "NONE" ? 3'b000 :
		CASCADE_SHIFT == 17 ? 3'b101 : 3'b001;

	generate
		if (PRE_ADDER == "NONE") begin
			`DSP("FALSE")
		end else begin
			`DSP("TRUE")
		end
	endgenerate
endmodule
