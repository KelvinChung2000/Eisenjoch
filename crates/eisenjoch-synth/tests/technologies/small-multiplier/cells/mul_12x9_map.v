module \$mul_12x9 #(
	parameter A_SIGNED = 0, B_SIGNED = 0, OUTPUT_REGS = 0
) (
	input CLK,
	input [11:0] A,
	input [8:0] B,
	input EN_OUT,
	output [20:0] Y
);
	MUL_12X9 #(.HOLDS(OUTPUT_REGS)) _TECHMAP_REPLACE_ (
		.CK(CLK), .CE(EN_OUT),
		.A({A_SIGNED & A[11], A}), .B({B_SIGNED & B[8], B}), .P(Y)
	);
endmodule
