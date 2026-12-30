module \$flip_flop #(
	parameter START = 0, RESET = 0
) (
	input CLK, EN, RST, D,
	output Q
);
	generate
		if (RESET)
			FDSE #(.INIT(START)) _TECHMAP_REPLACE_ (.C(CLK), .CE(EN), .S(RST), .D(D), .Q(Q));
		else
			FDRE #(.INIT(START)) _TECHMAP_REPLACE_ (.C(CLK), .CE(EN), .R(RST), .D(D), .Q(Q));
	endgenerate
endmodule
