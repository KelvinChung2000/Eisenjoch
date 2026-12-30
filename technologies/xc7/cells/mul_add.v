/// A DSP48E1 that multiplies.
typedef enum logic [1:0] {PRE_NONE, PRE_ADD, PRE_SUBTRACT} pre_adder_t;
typedef enum logic [1:0] {ADD_NONE, ADD_C, ADD_OUTPUT, ADD_CASCADE} addend_t;
typedef enum logic [1:0] {NEGATE_NONE, NEGATE_PRODUCT, NEGATE_ADDEND} negate_t;

module \$mul_add (
	input [1:0] A_REGS, B_REGS,
	input C_REGS, D_REGS, PRE_SUM_REGS, PRODUCT_REGS, OUTPUT_REGS,
	input pre_adder_t PRE_ADDER,
	input addend_t ADDEND,
	input CASCADE_SHIFT,
	input negate_t NEGATE,
	input CLK,
	input signed [24:0] A, D,
	input signed [17:0] B,
	input signed [47:0] C,
	(* chain_in *) input signed [47:0] CASCADE_IN,
	input EN_A1, EN_A2, EN_B1, EN_B2, EN_C, EN_D, EN_AD, EN_M, EN_P,
	input RST_A, RST_B, RST_C, RST_D, RST_M, RST_P,
	output signed [47:0] Y,
	(* chain_out *) output signed [47:0] CASCADE_OUT
);
	wire signed [24:0] a1, a, d, pre_sum;
	wire signed [17:0] b1, b;
	wire signed [47:0] c;
	wire signed [42:0] product;
	reg signed [47:0] held = 0;

	slot #(25) a_1 (A_REGS == 2, CLK, EN_A1, RST_A, A, a1);
	slot #(25) a_2 (A_REGS != 0, CLK, EN_A2, RST_A, a1, a);
	slot #(18) b_1 (B_REGS == 2, CLK, EN_B1, RST_B, B, b1);
	slot #(18) b_2 (B_REGS != 0, CLK, EN_B2, RST_B, b1, b);
	slot #(48) c_1 (C_REGS, CLK, EN_C, RST_C, C, c);
	slot #(25) d_1 (D_REGS, CLK, EN_D, RST_D, D, d);

	wire signed [24:0] raw_pre_sum = PRE_ADDER == PRE_ADD ? d + a : d - a;
	slot #(25) pre_sum_1 (PRE_SUM_REGS, CLK, EN_AD, RST_D, raw_pre_sum, pre_sum);
	wire signed [24:0] factor = PRE_ADDER == PRE_NONE ? a : pre_sum;

	wire signed [42:0] raw_product = factor * b;
	slot #(43) product_1 (PRODUCT_REGS, CLK, EN_M, RST_M, raw_product, product);

	wire signed [47:0] cascade = CASCADE_SHIFT ? CASCADE_IN >>> 17 : CASCADE_IN;
	wire signed [47:0] addend =
		ADDEND == ADD_C ? c :
		ADDEND == ADD_OUTPUT ? held :
		ADDEND == ADD_CASCADE ? cascade : 48'sd0;
	wire signed [47:0] sum =
		NEGATE == NEGATE_PRODUCT ? addend - product :
		NEGATE == NEGATE_ADDEND ? product - addend : addend + product;
	always @(posedge CLK)
		if (RST_P) held <= 0;
		else if (EN_P) held <= sum;
	assign Y = OUTPUT_REGS || ADDEND == ADD_OUTPUT ? held : sum;
	assign CASCADE_OUT = Y;
endmodule

/// A register that the cell can hold or leave out.
module slot #(parameter WIDTH = 1) (
	input USED, CLK, EN, RST,
	input signed [WIDTH-1:0] D,
	output signed [WIDTH-1:0] Q
);
	reg signed [WIDTH-1:0] held = 0;
	always @(posedge CLK)
		if (RST) held <= 0;
		else if (EN) held <= D;
	assign Q = USED ? held : D;
endmodule
