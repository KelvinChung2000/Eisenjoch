module \$shift_register_16 #(
	parameter [15:0] START = 0, FALLING = 0
) (
	input CLK, EN, D,
	input [3:0] TAP,
	output Q
);
	SRL16E #(.INIT(START), .IS_CLK_INVERTED(FALLING != 0)) _TECHMAP_REPLACE_ (
		.A0(TAP[0]), .A1(TAP[1]), .A2(TAP[2]), .A3(TAP[3]), .CE(EN), .CLK(CLK), .D(D), .Q(Q)
	);
endmodule
