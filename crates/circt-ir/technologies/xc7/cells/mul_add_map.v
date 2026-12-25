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
// The values of the options are those of the enums in mul_add.v.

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
		.PREG(OUTPUT_REGS || ADDEND == ADD_OUTPUT), \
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
		.INMODE({1'b0, PRE_ADDER == PRE_SUBTRACT, PRE_ADDER != PRE_NONE, 2'b00}), \
		.ALUMODE(NEGATE == NEGATE_PRODUCT ? 4'b0011 : NEGATE == NEGATE_ADDEND ? 4'b0001 : 4'b0000), \
		.OPMODE({Z, 4'b0101}), \
		.CARRYIN(NEGATE == NEGATE_ADDEND), \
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

module \$mul_add #(
	parameter [1:0] A_REGS = 0,
	parameter [1:0] B_REGS = 0,
	parameter [0:0] C_REGS = 0,
	parameter [0:0] D_REGS = 0,
	parameter [0:0] PRE_SUM_REGS = 0,
	parameter [0:0] PRODUCT_REGS = 0,
	parameter [0:0] OUTPUT_REGS = 0,
	parameter [1:0] PRE_ADDER = 0,
	parameter [1:0] ADDEND = 0,
	parameter [0:0] CASCADE_SHIFT = 0,
	parameter [1:0] NEGATE = 0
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
	localparam PRE_NONE = 0, PRE_SUBTRACT = 2;
	localparam ADD_NONE = 0, ADD_C = 1, ADD_OUTPUT = 2;
	localparam NEGATE_PRODUCT = 1, NEGATE_ADDEND = 2;

	localparam [2:0] Z =
		ADDEND == ADD_C ? 3'b011 :
		ADDEND == ADD_OUTPUT ? 3'b010 :
		ADDEND == ADD_NONE ? 3'b000 :
		CASCADE_SHIFT ? 3'b101 : 3'b001;

	generate
		if (PRE_ADDER == PRE_NONE) begin
			`DSP("FALSE")
		end else begin
			`DSP("TRUE")
		end
	endgenerate
endmodule
