module \$sum_of_products #(
	parameter [47:0] OUT_START = 0,
	parameter IN_REGS = 0, OUT_REGS = 0
) (
	input CLK, EN, RST,
	input signed [17:0] A, B, C, D,
	input signed [47:0] E,
	output signed [47:0] Y
);
	TWO_PRODUCTS #(.IN_STAGE(IN_REGS), .OUT_STAGE(OUT_REGS), .OUT_START(OUT_START)) _TECHMAP_REPLACE_ (
		.CK(CLK), .CE(EN), .SR(RST),
		.A0(A), .B0(B), .A1(C), .B1(D), .C(E), .P(Y)
	);
endmodule
