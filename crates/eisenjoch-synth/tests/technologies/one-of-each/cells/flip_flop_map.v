module \$flip_flop #(parameter START = 0) (input CLK, EN, D, output Q);
	DFFE #(.START(START)) _TECHMAP_REPLACE_ (.C(CLK), .E(EN), .D(D), .Q(Q));
endmodule
